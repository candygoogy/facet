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
    paint_extractor_glow, paint_flyout_in, paint_hint_with, paint_key_tips, paint_main_bar,
    paint_passing_label, paint_record_morph, paint_strip_morph, paint_text_highlights,
    paint_tooltip_with, place_toolbar,
};
use crate::draw::{
    Backing, PaintList, ViewTransform, paint_document, paint_document_list, paint_list,
    paint_selection_frame,
};
use crate::painter::{Backdrop, DASHED_MITER_LIMIT, Dashes, Painter, Under, clear_of_outline};
use crate::renderer::{Image, Renderer};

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
    /// A hint beside the pointer in WinUI's ToolTip look ([`crate::hint_beside`]), on top;
    /// it fades by [`Motion::hint_fade`].
    pub hint: Option<&'a Tooltip>,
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

/// How far a Text extractor line's undimmed box reaches past its words, in DIPs. TODO(F8
/// observe): Snipping Tool's.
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
        outer(on_screen.grow(pad)).intersect(&r)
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

/// Recognised words over the overlay's selection ([`crate::paint_text_layer`]): a faint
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

/// What the selection looks like now.
enum Shape<'a> {
    None,
    /// A rectangle being dragged, or selected (`true`: with handles).
    Rect(Rect, bool),
    /// A selected freeform shape, and its bounds.
    Path(&'a [Point], Rect),
    /// A freeform shape being drawn, and its bounds.
    Drawing(&'a [Point], Rect),
    /// The window under the pointer in Window mode, or the zone lit in Rectangle mode.
    Window(Rect),
}

impl<'a> Shape<'a> {
    fn of(s: &'a Selection) -> Shape<'a> {
        // Kept by the selection as the shape grows, so asking costs nothing.
        let freeform = |points: &[Point]| s.freeform_bounds().or_else(|| bounds(points));
        if let Some(region) = s.region() {
            return match region {
                Region::Rect(r) => Shape::Rect(*r, true),
                Region::Path(path) => {
                    let points = path.points();
                    match freeform(points) {
                        Some(b) => Shape::Path(points, b),
                        None => Shape::None,
                    }
                }
            };
        }
        if let Some(r) = s.dragging_rect() {
            return Shape::Rect(r, false);
        }
        if let Some(points) = s.drawing_points() {
            return match freeform(points) {
                Some(b) => Shape::Drawing(points, b),
                None => Shape::None,
            };
        }
        match s.hover_rect() {
            Some(r) => Shape::Window(r),
            None => Shape::None,
        }
    }

    /// As it shows with the marks `moving`: over a window, the light where it flies
    /// ([`SelectionMotion::light`]). Hit-testing and the capture keep the window's bounds.
    fn lit(self, moving: &SelectionMotion) -> Shape<'a> {
        match (self, moving.light) {
            (Shape::Window(_), Some(light)) => Shape::Window(light),
            (shape, _) => shape,
        }
    }

    /// The shape as the marks layer paints it with the marks `moving`: as [`Shape::lit`],
    /// but while the light flies from one window to another the bars' acrylic (the only
    /// thing of the marks layer the light changes) shows it where it was until it lands
    /// ([`SelectionMotion::bars_light`]); the compositor's dim follows the flight.
    fn lit_marks(self, moving: &SelectionMotion) -> Shape<'a> {
        match (self, moving.bars_light) {
            (Shape::Window(_), Some(held)) => Shape::Window(held),
            (shape, _) => shape.lit(moving),
        }
    }

    /// The dim's rectangular hole with the marks `moving`: the shape's rectangle, or with
    /// nothing to show a light that goes, open under its cover until its fade ends
    /// ([`SelectionMotion::light_fade`]); the marks draw nothing there.
    fn dim_hole(&self, moving: &SelectionMotion) -> Option<Rect> {
        match self {
            Shape::Rect(r, _) | Shape::Window(r) => Some(*r),
            Shape::None => moving.light_fade.filter(LightFade::goes).map(|f| f.rect),
            Shape::Path(..) | Shape::Drawing(..) => None,
        }
    }

    /// The undimmed area, as a polygon on pixel edges.
    fn hole(&self) -> Hole {
        match self {
            Shape::Rect(r, _) | Shape::Window(r) => Hole::Corners(corners(*r)),
            Shape::Path(points, _) => Hole::Points(points.iter().map(|p| centre(*p)).collect()),
            Shape::None | Shape::Drawing(..) => Hole::Points(Vec::new()),
        }
    }

    /// The rectangle the size label belongs to.
    fn bounds(&self) -> Option<Rect> {
        match self {
            Shape::Rect(r, _) | Shape::Window(r) => Some(*r),
            Shape::Path(_, b) | Shape::Drawing(_, b) => Some(*b),
            Shape::None => None,
        }
    }
}

/// The selection shape as the marks layer sees it: in `selection_on_marks` fallback, the
/// marks layer paints the dim itself so hover lights follow the live spring ([`Shape::lit`]);
/// on the normal compositor path, `bars_light` holds bar acrylic steady until landing
/// ([`Shape::lit_marks`]).
fn marks_shape<'a>(view: &OverlayView<'a>, moving: &SelectionMotion) -> Shape<'a> {
    let shape = Shape::of(view.selection);
    if view.markup.selection_on_marks {
        shape.lit(moving)
    } else {
        shape.lit_marks(moving)
    }
}

/// Everything the `selection_on_marks` fallback paints on the marks layer for the dim hole,
/// fading light cover, and rectangle frame. Shared by the painter (`paint_overlay_in`) and
/// [`Footprint`] so any change on screen also changes the footprint and dirties its full area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FallbackPaint {
    /// Rectangular undimmed hole painted in the dim (the live light / selection rectangle, or
    /// an outgoing `light_fade` hole while it fades).
    dim_hole: Option<Rect>,
    /// Fading dim cover painted over `dim_hole`: `(rect, opacity.min(1.0).to_bits())` while
    /// `dim_hole.is_some()` and `opacity > 0.0`.
    light_cover: Option<(Rect, u32)>,
    /// Rectangle selection frame painted on marks: `Some((rect, handles))` for
    /// `Shape::Rect(rect, handles)` when marks are not hidden by the extractor.
    frame: Option<(Rect, bool)>,
}

impl FallbackPaint {
    fn of(view: &OverlayView<'_>, shape: &Shape<'_>, moving: &SelectionMotion) -> FallbackPaint {
        let dim_hole = shape.dim_hole(moving);
        let light_cover = dim_hole.and_then(|_| {
            moving
                .light_fade
                .filter(|f| f.opacity > 0.0)
                .map(|f| (f.rect, f.opacity.min(1.0).to_bits()))
        });
        let frame = match *shape {
            Shape::Rect(r, handles) if !view.markup.extractor.is_some_and(|e| !e.marks) => {
                Some((r, handles))
            }
            _ => None,
        };
        FallbackPaint {
            dim_hole,
            light_cover,
            frame,
        }
    }
}

/// The undimmed area's polygon: a rectangle's corners without a copy on the heap, or a
/// shape's points.
pub(crate) enum Hole {
    Corners([PointF; 4]),
    Points(Vec<PointF>),
}

impl Hole {
    pub(crate) fn rect(r: Rect) -> Hole {
        Hole::Corners(corners(r))
    }

    pub(crate) fn points(&self) -> &[PointF] {
        match self {
            Hole::Corners(c) => c,
            Hole::Points(p) => p,
        }
    }
}

/// The undimmed hole that marks-layer acrylic sees for `selection` with `moving`
/// (`SelectionMotion::SETTLED` for the Text extractor), plus the rectangle itself when
/// rectangular (for fast hint-overlap checks).
pub(crate) fn marks_hole(
    selection: &Selection,
    moving: &SelectionMotion,
    extractor: bool,
) -> (Hole, Option<Rect>) {
    let m = if extractor {
        SelectionMotion::SETTLED
    } else {
        *moving
    };
    let shape = Shape::of(selection).lit_marks(&m);
    let rect = match &shape {
        Shape::Rect(r, _) | Shape::Window(r) => Some(*r),
        Shape::None | Shape::Path(..) | Shape::Drawing(..) => None,
    };
    (shape.hole(), rect)
}

fn corners(r: Rect) -> [PointF; 4] {
    let f = RectF::from(r);
    [
        PointF {
            x: f.left,
            y: f.top,
        },
        PointF {
            x: f.right,
            y: f.top,
        },
        PointF {
            x: f.right,
            y: f.bottom,
        },
        PointF {
            x: f.left,
            y: f.bottom,
        },
    ]
}

/// The centre of pixel `p`.
fn centre(p: Point) -> PointF {
    PointF {
        x: p.x as f32 + 0.5,
        y: p.y as f32 + 0.5,
    }
}

fn bounds(points: &[Point]) -> Option<Rect> {
    let first = points.first()?;
    let start = Rect {
        left: first.x,
        top: first.y,
        right: first.x + 1,
        bottom: first.y + 1,
    };
    Some(points.iter().fold(start, |r, p| Rect {
        left: r.left.min(p.x),
        top: r.top.min(p.y),
        right: r.right.max(p.x + 1),
        bottom: r.bottom.max(p.y + 1),
    }))
}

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
            Some(paint_list(d.doc, d.in_progress, d.hidden))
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
        let moving = if view.markup.extractor.is_some() {
            SelectionMotion::SETTLED
        } else {
            view.motion.marks
        };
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
                Some(paint_list(d.doc, d.in_progress, d.hidden))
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

/// The bottom layer of one monitor's overlay window: its frozen picture, undimmed, pixel
/// for pixel over `monitor` (virtual-desktop coordinates, as in [`paint_overlay`]).
pub fn paint_picture(p: &mut Painter<'_>, frozen_part: &Image, monitor: Rect) {
    let size = frozen_part.size();
    let whole = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(size.w).unwrap_or(i32::MAX),
        bottom: i32::try_from(size.h).unwrap_or(i32::MAX),
    };
    p.bitmap(
        frozen_part,
        whole,
        RectF::from(whole.translate(monitor.left, monitor.top)),
    );
}

/// Where the desktop compositor dims one monitor (`monitor`, virtual-desktop pixels) around
/// the selection of `selection`: the bands above, below, left and right of its rectangular
/// hole, which together cover every pixel outside it that [`paint_overlay`] dims, and
/// nothing else. Empty bands show nothing. With no hole on this monitor (nothing selected,
/// a freeform shape being drawn, a selection on another monitor), the first band is the
/// whole monitor.
///
/// Over a window, the hole is the light where it flies with the marks `moving`
/// ([`SelectionMotion::light`]), on whole pixels: the bands move with the line, with no
/// pixel painted.
///
/// `None` for a selected freeform shape: its hole is no rectangle, so its dim is painted
/// into the marks layer instead ([`paint_marks`]).
pub fn dim_bands(
    selection: &Selection,
    moving: &SelectionMotion,
    monitor: Rect,
) -> Option<[Rect; 4]> {
    let shape = Shape::of(selection).lit(moving);
    match shape {
        Shape::Path(..) => None,
        _ => Some(bands_around(monitor, shape.dim_hole(moving))),
    }
}

/// The parts of `monitor` outside `hole`, as [`Painter::fill_around`] fills them: above
/// and below across the whole width, left and right between them.
fn bands_around(monitor: Rect, hole: Option<Rect>) -> [Rect; 4] {
    let m = monitor;
    let none = Rect {
        right: m.left,
        bottom: m.top,
        ..m
    };
    let Some(h) = hole.and_then(|h| h.intersect(&m)).filter(|h| !h.is_empty()) else {
        return [m, none, none, none];
    };
    [
        Rect { bottom: h.top, ..m },
        Rect { top: h.bottom, ..m },
        Rect {
            left: m.left,
            top: h.top,
            right: h.left,
            bottom: h.bottom,
        },
        Rect {
            left: h.right,
            top: h.top,
            right: m.right,
            bottom: h.bottom,
        },
    ]
}

/// The line over the window under the pointer, `window`, at its final look, with its
/// shadow (at `scale_percent`, over a dim of `dim`, `dark` the theme's): what the
/// compositor's zone line ([`crate::ZoneLine`]) shows, cut from this painted once round its
/// template ([`line_template`], [`line_pieces`]). Only within [`marks_reach`] outside the
/// window and [`marks_inner_reach`] inside it.
pub fn paint_highlight(
    p: &mut Painter<'_>,
    window: Rect,
    scale_percent: u32,
    dim: f32,
    dark: bool,
) {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let marks = Marks {
        width: px(OUTLINE_DIP).max(1.0),
        halo: px(HALO_DIP).max(1.0),
        dashes: OUTLINE_DASHES,
    };
    let shadow_opacity = if dim > 0.0 {
        (dim / dim_for_theme(dark)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if shadow_opacity > 0.0 {
        p.glow_around_rect(
            window,
            dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale_percent),
            &CUTOUT_SHADOW_STOPS,
            DIM_RGB,
            shadow_opacity,
        );
    }
    let look = Outline {
        gap: 0.0,
        step: 0.0,
        opacity: 1.0,
    };
    marks.outline(p, inset(RectF::from(window), marks.width / 2.0), look);
}

/// The zone line's template at one scale: [`paint_highlight`] round `window` in a surface
/// `size` pixels square. Its line, halo and shadow reach `out` pixels outside the window and
/// `inner` inside it, and are the same all along each edge between its corners' `inner`
/// pixels: the zone line's pieces ([`line_pieces`]) cut the corners out of it as they are
/// and stretch one row or column of each edge to any length, so a line round any window is
/// these pixels, never painted again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineTemplate {
    /// How far the line's pixels reach outside its window.
    pub out: i32,
    /// How far they reach inside it.
    pub inner: i32,
    /// The window it is painted round, in the surface's pixels.
    pub window: Rect,
    /// The surface's side.
    pub size: i32,
}

/// [`LineTemplate`] at `scale_percent`.
pub fn line_template(scale_percent: u32) -> LineTemplate {
    let out = marks_reach(scale_percent).max(dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale_percent)) + 2;
    let inner = marks_inner_reach(scale_percent) + 2;
    // Each edge keeps this many pixels the same between its corners.
    const RUN: i32 = 8;
    let side = 2 * inner + 2 * RUN;
    LineTemplate {
        out,
        inner,
        window: Rect {
            left: out,
            top: out,
            right: out + side,
            bottom: out + side,
        },
        size: 2 * out + side,
    }
}

/// One piece of the zone line ([`line_pieces`]): the part `clip` of the template (its
/// pixels), shown at `x × scale.0 + offset.0`, `y × scale.1 + offset.1` (whole pixels).
/// A corner is moved alone; an edge is one row or column stretched along its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinePiece {
    /// The template's pixels it shows; empty: none.
    pub clip: Rect,
    /// Its stretch across and down (1: none).
    pub scale: (i32, i32),
    /// Where its pixels go, after the stretch.
    pub offset: (i32, i32),
}

impl LinePiece {
    /// Where it shows, in the pixels `rect` was in.
    pub fn shown(&self) -> Rect {
        let c = self.clip;
        Rect {
            left: c.left * self.scale.0 + self.offset.0,
            top: c.top * self.scale.1 + self.offset.1,
            right: c.right * self.scale.0 + self.offset.0,
            bottom: c.bottom * self.scale.1 + self.offset.1,
        }
    }
}

/// The zone line round `rect` (any pixels) as eight pieces of template `t`: the four
/// corners, then the top, bottom, left and right edges. They do not overlap, and together
/// they show what [`paint_highlight`] paints round `rect` (but for a window narrower than two
/// corners, whose corners meet halfway). No piece is painted: placing a line is moving
/// pieces.
pub fn line_pieces(t: &LineTemplate, rect: Rect) -> [LinePiece; 8] {
    let (w, h) = (rect.width() as i32, rect.height() as i32);
    let tw = t.window;
    let (o, l, tp, r, b) = (t.out, rect.left, rect.top, rect.right, rect.bottom);
    let corner = |clip: Rect, dx: i32, dy: i32| LinePiece {
        clip,
        scale: (1, 1),
        offset: (dx, dy),
    };
    let clip = |left, top, right, bottom| Rect {
        left,
        top,
        right,
        bottom,
    };
    let none = Rect::default();
    let empty = corner(none, 0, 0);
    let exact_x = w == tw.width() as i32 && w < 2 * t.inner;
    let exact_y = h == tw.height() as i32 && h < 2 * t.inner;
    if exact_x && exact_y {
        return [
            corner(
                clip(tw.left - o, tw.top - o, tw.right + o, tw.bottom + o),
                l - tw.left,
                tp - tw.top,
            ),
            empty,
            empty,
            empty,
            empty,
            empty,
            empty,
            empty,
        ];
    }
    // How far each corner reaches inward: `inner`, but halfway across a small window.
    let left_in = t.inner.min(w / 2);
    let right_in = t.inner.min(w - left_in);
    let top_in = t.inner.min(h / 2);
    let bottom_in = t.inner.min(h - top_in);
    // The row and the column each edge stretches: the middle of the template's edges.
    let cx = (tw.left + tw.right) / 2;
    let cy = (tw.top + tw.bottom) / 2;
    let across = w - left_in - right_in;
    let down = h - top_in - bottom_in;
    let edge_x = |top: i32, bottom: i32, dy: i32| {
        if across > 0 {
            LinePiece {
                clip: clip(cx, top, cx + 1, bottom),
                scale: (across, 1),
                offset: (l + left_in - cx * across, dy),
            }
        } else {
            empty
        }
    };
    let edge_y = |left: i32, right: i32, dx: i32| {
        if down > 0 {
            LinePiece {
                clip: clip(left, cy, right, cy + 1),
                scale: (1, down),
                offset: (dx, tp + top_in - cy * down),
            }
        } else {
            empty
        }
    };
    if exact_x {
        return [
            corner(
                clip(tw.left - o, tw.top - o, tw.right + o, tw.top + top_in),
                l - tw.left,
                tp - tw.top,
            ),
            empty,
            corner(
                clip(
                    tw.left - o,
                    tw.bottom - bottom_in,
                    tw.right + o,
                    tw.bottom + o,
                ),
                l - tw.left,
                b - tw.bottom,
            ),
            empty,
            empty,
            empty,
            edge_y(tw.left - o, tw.right + o, l - tw.left),
            empty,
        ];
    }
    if exact_y {
        return [
            corner(
                clip(tw.left - o, tw.top - o, tw.left + left_in, tw.bottom + o),
                l - tw.left,
                tp - tw.top,
            ),
            corner(
                clip(tw.right - right_in, tw.top - o, tw.right + o, tw.bottom + o),
                r - tw.right,
                tp - tw.top,
            ),
            empty,
            empty,
            edge_x(tw.top - o, tw.bottom + o, tp - tw.top),
            empty,
            empty,
            empty,
        ];
    }
    [
        corner(
            clip(tw.left - o, tw.top - o, tw.left + left_in, tw.top + top_in),
            l - tw.left,
            tp - tw.top,
        ),
        corner(
            clip(
                tw.right - right_in,
                tw.top - o,
                tw.right + o,
                tw.top + top_in,
            ),
            r - tw.right,
            tp - tw.top,
        ),
        corner(
            clip(
                tw.left - o,
                tw.bottom - bottom_in,
                tw.left + left_in,
                tw.bottom + o,
            ),
            l - tw.left,
            b - tw.bottom,
        ),
        corner(
            clip(
                tw.right - right_in,
                tw.bottom - bottom_in,
                tw.right + o,
                tw.bottom + o,
            ),
            r - tw.right,
            b - tw.bottom,
        ),
        edge_x(tw.top - o, tw.top + top_in, tp - tw.top),
        edge_x(tw.bottom - bottom_in, tw.bottom + o, b - tw.bottom),
        edge_y(tw.left - o, tw.left + left_in, l - tw.left),
        edge_y(tw.right - right_in, tw.right + o, r - tw.right),
    ]
}

/// Active magnetic snap highlight carried by [`SelectionLineView`] when resizing a standing
/// rectangle against a magnetic edge (`!guides.is_point() && guides.fade > 0`), so the
/// luminous snapped edge composites strictly beneath the single white handle pass and the
/// accent corner bracket composites above it in the same commit as the dim bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionSnapView {
    /// Active magnetic snap guides (virtual-desktop pixels).
    pub guides: SnapGuides,
    /// Theme accent colour (BGRA).
    pub accent: [u8; 4],
}

/// What the compositor's selection line ([`crate::SelectionLine`]) shows for a rectangle
/// selection on one frame, in virtual-desktop pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionLineView {
    /// The selection rectangle (virtual-desktop pixels).
    pub rect: Rect,
    /// Corner brackets and side handles are shown (`true`: selected rectangle; `false`:
    /// dragging).
    pub handles: bool,
    /// The Text extractor's 1-pixel dashed outline just outside `rect` (`true`) or the
    /// normal 2-DIP outline just inside `rect` (`false`).
    pub thin: bool,
    /// Outer 14-DIP cutout lift shadow is shown (`false` during recording hand-off fade).
    pub shadow: bool,
    /// Outline's dash gaps as a share of the selection's gap (`0.0`: solid; `1.0`: dashed).
    pub gap: f32,
    /// Outline's clockwise dash step as a share of one dash and gap (`0.0`: at rest).
    pub step: f32,
    /// Outline opacity (`0.0` to `1.0`).
    pub outline_opacity: f32,
    /// Corner-bracket and side-handle grow progress (`0.0` to `1.0`) when `handles`.
    pub handle_grow: f32,
    /// Corner-bracket and side-handle opacity (`0.0` to `1.0`) when `handles`.
    pub handle_opacity: f32,
    /// Active magnetic snap highlight for a standing selection (`handles == true`).
    pub snap: Option<SelectionSnapView>,
}

/// What the compositor's selection line shows for `selection`, `motion`, `extractor`,
/// `snap_guides`, `accent` and `exiting` (virtual-desktop pixels); `None` when no rectangle
/// selection's marks are shown. During an unheld exit (`exiting` with no
/// `exiting_marks_fade`), callers keep the line frozen where it was and fade the layer on
/// the compositor.
pub fn selection_line_of(
    selection: &Selection,
    motion: &Motion,
    extractor: Option<&ExtractorView<'_>>,
    snap_guides: Option<SnapGuides>,
    accent: [u8; 4],
    exiting: bool,
) -> Option<SelectionLineView> {
    let thin = extractor.is_some();
    let moving = if thin {
        SelectionMotion::SETTLED
    } else {
        motion.marks
    };
    let shape = Shape::of(selection).lit_marks(&moving);
    if exiting {
        let fade = motion.exiting_marks_fade.filter(|&f| f > 0.0)?;
        let Shape::Rect(rect, handles) = shape else {
            return None;
        };
        return Some(SelectionLineView {
            rect,
            handles,
            thin: false,
            shadow: false,
            gap: 1.0,
            step: 0.0,
            outline_opacity: fade,
            handle_grow: if handles { 0.35 + 0.65 * fade } else { 0.0 },
            handle_opacity: if handles { fade } else { 0.0 },
            snap: None,
        });
    }
    if extractor.is_some_and(|e| !e.marks || e.lines.is_some()) {
        return None;
    }
    let Shape::Rect(rect, handles) = shape else {
        return None;
    };
    let (gap, step, handle_grow, handle_opacity) = if handles {
        let (grow, opacity) = moving.handles.unwrap_or((1.0, 1.0));
        (
            moving.gap.unwrap_or(1.0),
            moving.step.unwrap_or(0.0),
            grow,
            opacity,
        )
    } else {
        (1.0, 0.0, 0.0, 0.0)
    };
    let snap = if handles {
        snap_guides
            .filter(|g| !g.is_point() && g.fade > 0 && (g.x.is_some() || g.y.is_some()))
            .map(|guides| SelectionSnapView { guides, accent })
    } else {
        None
    };
    Some(SelectionLineView {
        rect,
        handles,
        thin,
        shadow: true,
        gap,
        step,
        outline_opacity: 1.0,
        handle_grow,
        handle_opacity,
        snap,
    })
}

/// The [`Marks`] parameters for `scale_percent` and `thin` (Text extractor's 1-pixel line).
fn selection_marks_style(scale_percent: u32, thin: bool) -> Marks {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    if thin {
        Marks {
            width: 1.0,
            halo: 1.0,
            dashes: Dashes {
                dash: px(THIN_DASH_DIP).max(1.0),
                gap: px(THIN_GAP_DIP).max(1.0),
                offset: 0.0,
            },
        }
    } else {
        Marks {
            width: px(OUTLINE_DIP).max(1.0),
            halo: px(HALO_DIP).max(1.0),
            dashes: OUTLINE_DASHES,
        }
    }
}

/// The centre line of a rectangle selection's outline: inset by half the white width for a
/// normal selection, or expanded by half a pixel outside `rect` for the Text extractor.
fn selection_outline_line(rect: Rect, width: f32, thin: bool) -> RectF {
    if thin {
        RectF::from(rect).grow(width / 2.0)
    } else {
        inset(RectF::from(rect), width / 2.0)
    }
}

/// [`LineTemplate`] for the selection line's base layer (cutout shadow and outline dark
/// halo) at `scale_percent` and `thin`, clamping any axis narrower than the outline width
/// (`!thin && side < width`) inside the same surface allocation so opposite halos match
/// `paint_overlay` pixel-for-pixel.
pub fn selection_base_template_for(
    scale_percent: u32,
    thin: bool,
    rect_size: Size,
) -> LineTemplate {
    let mut t = selection_base_template(scale_percent, thin);
    if thin {
        return t;
    }
    let min_side = selection_marks_style(scale_percent, false).width as i32;
    let w = rect_size.w as i32;
    let h = rect_size.h as i32;
    if w > 0 && w < min_side {
        t.window.right = t.window.left + w;
    }
    if h > 0 && h < min_side {
        t.window.bottom = t.window.top + h;
    }
    t
}

/// [`LineTemplate`] for the selection line's base layer (cutout shadow and outline dark
/// halo) at `scale_percent` and `thin`.
pub fn selection_base_template(scale_percent: u32, thin: bool) -> LineTemplate {
    let marks = selection_marks_style(scale_percent, thin);
    let out = marks_reach(scale_percent).max(dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale_percent)) + 2;
    let inner = if thin {
        (marks.halo as i32).max(1) + 2
    } else {
        ((marks.width + marks.halo) as i32).max(1) + 2
    };
    const RUN: i32 = 8;
    let side = 2 * inner + 2 * RUN;
    LineTemplate {
        out,
        inner,
        window: Rect {
            left: out,
            top: out,
            right: out + side,
            bottom: out + side,
        },
        size: 2 * out + side,
    }
}

/// Paints the selection line's uniform base layer (cutout lift shadow and solid outline
/// dark halo) round `window` into the template surface of [`selection_base_template`].
#[allow(
    clippy::too_many_arguments,
    reason = "selection base look parameters match overlay painting"
)]
pub fn paint_selection_base(
    p: &mut Painter<'_>,
    window: Rect,
    scale_percent: u32,
    dim: f32,
    dark: bool,
    thin: bool,
    shadow: bool,
    outline_opacity: f32,
) {
    let marks = selection_marks_style(scale_percent, thin);
    let shadow_opacity = if shadow && dim > 0.0 {
        (dim / dim_for_theme(dark)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if shadow_opacity > 0.0 {
        p.glow_around_rect(
            window,
            dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale_percent),
            &CUTOUT_SHADOW_STOPS,
            DIM_RGB,
            shadow_opacity,
        );
    }
    if outline_opacity > 0.0 {
        let line = selection_outline_line(window, marks.width, thin);
        marks.outline_halo(p, line, outline_opacity);
    }
}

/// The integer pixel dash specification for the compositor's dashed white outline
/// ([`selection_dash_spec`], [`selection_dash_pieces`], [`paint_dash_strip`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionDashSpec {
    /// White line thickness in physical pixels (`>= 1`).
    pub width: u32,
    /// Lit dash run length in physical pixels (`>= 1`).
    pub dash: u32,
    /// Transparent gap length in physical pixels (`0`: solid white line).
    pub gap: u32,
    /// Pattern period (`dash + gap`, `>= 1`).
    pub period: u32,
    /// Clockwise pattern offset in physical pixels (`0..period`).
    pub skip: i32,
    /// `true` when the white outline sits outside `rect` (Text extractor), `false` inside.
    pub outside: bool,
    /// Premultiplied white alpha byte (`0..=255`).
    pub alpha: u8,
}

/// Computes the exact pixel [`SelectionDashSpec`] matching [`Marks::outline_white`] and
/// [`Painter::stroke_rect_dashed_faded`].
pub fn selection_dash_spec(
    scale_percent: u32,
    thin: bool,
    gap: f32,
    step: f32,
    opacity: f32,
) -> SelectionDashSpec {
    let marks = selection_marks_style(scale_percent, thin);
    let width_f = marks.width;
    let width = width_f.round().max(1.0) as u32;
    let alpha = (255.0 * opacity.clamp(0.0, 1.0)).round() as u8;
    let d = marks.dashes;
    let px = |v: f32| (v * width_f).round().max(0.0) as u32;
    if gap <= 0.0 {
        let period = (px(d.dash).max(1) + px(d.gap)).max(1);
        return SelectionDashSpec {
            width,
            dash: period,
            gap: 0,
            period,
            skip: 0,
            outside: thin,
            alpha,
        };
    }
    let period_units = d.dash + d.gap;
    let gap_units = d.gap * gap.min(1.0);
    let dash_units = period_units - gap_units;
    let offset = d.offset - period_units * step;
    let dash = px(dash_units).max(1);
    let gap_px = px(gap_units);
    let period = dash + gap_px;
    let skip = (offset * width_f).rem_euclid(period as f32).round() as i32 % period as i32;
    SelectionDashSpec {
        width,
        dash,
        gap: gap_px,
        period,
        skip,
        outside: thin,
        alpha,
    }
}

/// Builds the premultiplied-BGRA horizontal (`length × spec.width`) or vertical
/// (`spec.width × length`) dash strip bitmap for [`SelectionDashSpec`].
pub fn paint_dash_strip(horizontal: bool, spec: &SelectionDashSpec, length: u32) -> Bitmap {
    let length = length.max(1);
    let w_px = spec.width.max(1);
    let size = if horizontal {
        Size { w: length, h: w_px }
    } else {
        Size { w: w_px, h: length }
    };
    let mut bmp = Bitmap::new(size);
    if spec.alpha == 0 {
        return bmp;
    }
    let lit = [spec.alpha; 4];
    let period = spec.period.max(1);
    if horizontal {
        let row_bytes = (length as usize) * 4;
        for x in 0..length {
            if x % period < spec.dash {
                let off = (x as usize) * 4;
                bmp.bgra[off..off + 4].copy_from_slice(&lit);
            }
        }
        for y in 1..w_px as usize {
            let dst = y * row_bytes;
            bmp.bgra.copy_within(0..row_bytes, dst);
        }
    } else {
        for y in 0..length {
            if y % period < spec.dash {
                let row = (y * w_px) as usize * 4;
                for x in 0..w_px as usize {
                    let off = row + x * 4;
                    bmp.bgra[off..off + 4].copy_from_slice(&lit);
                }
            }
        }
    }
    bmp
}

/// The four dashed white outline pieces (`[top, right, bottom, left]`) for `rect` (window
/// pixels) on a monitor of `monitor_size`: `top` and `bottom` index into the horizontal
/// strip of length `monitor_size.w + spec.period`, `right` and `left` into the vertical
/// strip of length `monitor_size.h + spec.period`. Every piece has scale `(1, 1)` and
/// matches [`Painter::stroke_rect_dashed_faded`] pixel for pixel.
pub fn selection_dash_pieces(
    spec: &SelectionDashSpec,
    rect: Rect,
    monitor_size: Size,
) -> [LinePiece; 4] {
    let empty = LinePiece {
        clip: Rect::default(),
        scale: (1, 1),
        offset: (0, 0),
    };
    if rect.is_empty() || spec.alpha == 0 || monitor_size.w == 0 || monitor_size.h == 0 {
        return [empty; 4];
    }
    let w_px = spec.width as i32;
    let o = if spec.outside {
        grow_px(rect, w_px)
    } else {
        rect
    };
    let mon = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(monitor_size.w).unwrap_or(i32::MAX),
        bottom: i32::try_from(monitor_size.h).unwrap_or(i32::MAX),
    };
    let period = spec.period.max(1) as i32;
    let dash = spec.dash as i32;
    let skip = spec.skip;

    let horiz = |band: Rect, phase_at: i32| -> LinePiece {
        let Some(v) = band.intersect(&mon).filter(|r| !r.is_empty()) else {
            return empty;
        };
        let sx = (v.left - phase_at).rem_euclid(period);
        LinePiece {
            clip: Rect {
                left: sx,
                top: 0,
                right: sx + (v.right - v.left),
                bottom: v.bottom - v.top,
            },
            scale: (1, 1),
            offset: (v.left - sx, v.top),
        }
    };
    let vert = |band: Rect, phase_at: i32| -> LinePiece {
        let Some(v) = band.intersect(&mon).filter(|r| !r.is_empty()) else {
            return empty;
        };
        let sy = (v.top - phase_at).rem_euclid(period);
        LinePiece {
            clip: Rect {
                left: 0,
                top: sy,
                right: v.right - v.left,
                bottom: sy + (v.bottom - v.top),
            },
            scale: (1, 1),
            offset: (v.left, v.top - sy),
        }
    };

    let top = horiz(
        Rect {
            bottom: (o.top + w_px).min(o.bottom),
            ..o
        },
        o.left - skip,
    );
    let right = vert(
        Rect {
            left: (o.right - w_px).max(o.left),
            ..o
        },
        o.top - skip,
    );
    let bottom = horiz(
        Rect {
            top: (o.bottom - w_px).max(o.top),
            ..o
        },
        o.right - dash + skip,
    );
    let left = vert(
        Rect {
            right: (o.left + w_px).min(o.right),
            ..o
        },
        o.bottom - dash + skip,
    );
    [top, right, bottom, left]
}

/// Layout of the small template surface holding the selection's corner brackets and side
/// pills (halo and white passes) for one `(scale_percent, thin, grow)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HandlesTemplate {
    /// Surface dimensions in physical pixels.
    pub size: Size,
    /// Padding outside the template rectangle in each corner box.
    pub out: i32,
    /// How far a corner bracket's halo reaches inward from the rectangle's edge.
    pub corner_in: i32,
    /// Side length of the square halo and white corner boxes (`white` starts at `x = corner_box`).
    pub corner_box: i32,
    /// Template rectangle in the halo corner box (`[0..corner_box, 0..corner_box]`).
    pub window: Rect,
    /// Whether corner brackets have non-zero length (`grown >= 0.5`).
    pub brackets_shown: bool,
    /// Outline centre-line inset from the rectangle's outer edge (`-0.5` for `thin`).
    inset_f: f32,
    /// Outline stroke width in physical pixels.
    outline_width: f32,
    /// Whether this template uses the Text extractor's thin outline placement.
    thin: bool,
    /// True when `window` width was clamped to an exact tiny rectangle width (`< min_corner_span`).
    exact_x: bool,
    /// True when `window` height was clamped to an exact tiny rectangle height (`< min_corner_span`).
    exact_y: bool,
    /// Corner bracket stroke thickness in pixels.
    thick: f32,
    /// Corner bracket arm length (minus half thickness) when apart.
    arm: f32,
    /// Minimum side length for side pills to show.
    room: f32,
    /// Straight horizontal/vertical bracket arm reach inward from the rectangle's edge,
    /// for bridging tiny rectangles where corners meet.
    straight_in: i32,
    /// Horizontal pill cell dimensions and row origin `y` (`[halo_even, halo_odd, white_even, white_odd]`).
    h_pill: (i32, i32, i32),
    /// Vertical pill cell dimensions and row origin `y` (`[halo_even, halo_odd, white_even, white_odd]`).
    v_pill: (i32, i32, i32),
    /// Pill length and thickness in pixels.
    pill_long: f32,
    pill_short: f32,
    /// Dark halo width in pixels.
    halo: f32,
}

/// Computes the [`HandlesTemplate`] layout for `scale_percent`, `thin` and `grow` (`0.0..=1.0`).
pub fn handles_template(scale_percent: u32, thin: bool, grow: f32) -> HandlesTemplate {
    handles_template_for(scale_percent, thin, grow, Size { w: 0, h: 0 })
}

/// Computes the [`HandlesTemplate`] layout for `scale_percent`, `thin`, `grow` (`0.0..=1.0`)
/// and a target rectangle `rect_size`. For normal selections (`w` and `h` wide enough that
/// opposite bracket strokes and halos never meet across the midpoint), this returns the fixed
/// reusable template; for tiny axes, `window` clamps to that exact axis inside the same
/// surface dimensions so opposite brackets merge identically to [`paint_frame`].
pub fn handles_template_for(
    scale_percent: u32,
    thin: bool,
    grow: f32,
    rect_size: Size,
) -> HandlesTemplate {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let marks = selection_marks_style(scale_percent, thin);
    let thick = px(BRACKET_DIP);
    let halo = marks.halo;
    let inset_f = if thin { -0.5 } else { marks.width / 2.0 };
    let grow = grow.clamp(0.0, 1.0);
    let max_arm = (px(BRACKET_ARM_DIP) - thick / 2.0).max(0.0);
    let grown = px(BRACKET_ARM_DIP) * grow;
    let brackets_shown = grown >= 0.5;
    let arm = (grown - thick / 2.0).max(0.0);
    let max_pill_long = px(PILL_LENGTH_DIP);
    let max_pill_short = px(PILL_DIP);
    let pill_scale = 0.5 + 0.5 * grow;
    let pill_long = max_pill_long * pill_scale;
    let pill_short = max_pill_short * pill_scale;
    let room = 2.0 * px(BRACKET_ARM_DIP) + px(PILL_LENGTH_DIP) + 2.0 * px(PILL_ROOM_DIP);
    let out = ((thick.max(max_pill_short) / 2.0 + halo - inset_f).ceil() as i32).max(0) + 2;
    let reach_in = |a: f32| {
        ((inset_f + a + thick / 2.0 + halo).ceil() as i32)
            .max((inset_f + a + thick).ceil() as i32)
            .max(1)
            + 2
    };
    // Box dimensions use full `grow = 1.0` so handle-grow / recording-retract animations
    // reuse one virtual surface without reallocating it per frame.
    let box_in = reach_in(max_arm);
    let corner_in = reach_in(arm).min(box_in);
    let corner_side = 2 * box_in + 8;
    let corner_box = 2 * out + corner_side;
    // Opposite bracket arms/halos can share midpoint pixels whenever a side is narrower than
    // twice the inward reach of one side's bracket + halo.
    let min_corner_span = 2 * ((inset_f + thick / 2.0 + halo).ceil() as i32).max(1) + 2;
    let exact_x = rect_size.w > 0 && (rect_size.w as i32) < min_corner_span;
    let exact_y = rect_size.h > 0 && (rect_size.h as i32) < min_corner_span;
    let win_w = if exact_x {
        rect_size.w as i32
    } else {
        corner_side
    };
    let win_h = if exact_y {
        rect_size.h as i32
    } else {
        corner_side
    };
    let window = Rect {
        left: out,
        top: out,
        right: out + win_w,
        bottom: out + win_h,
    };
    let straight_start = (inset_f + thick / 2.0 + halo).ceil() as i32;
    let straight_end = (inset_f + arm).floor() as i32;
    let straight_in = if straight_end > straight_start {
        straight_end
    } else {
        0
    };
    let h_pill_w = (max_pill_long + 2.0 * halo).ceil() as i32 + 4;
    let h_pill_h = (max_pill_short + 2.0 * halo).ceil() as i32 + 4;
    let v_pill_w = h_pill_h;
    let v_pill_h = h_pill_w;
    let h_y = corner_box;
    let v_y = h_y + h_pill_h;
    let total_w = (2 * corner_box).max(4 * h_pill_w).max(4 * v_pill_w).max(1) as u32;
    let total_h = (v_y + v_pill_h).max(1) as u32;
    HandlesTemplate {
        size: Size {
            w: total_w,
            h: total_h,
        },
        out,
        corner_in,
        corner_box,
        window,
        brackets_shown,
        inset_f,
        outline_width: marks.width,
        thin,
        exact_x,
        exact_y,
        thick,
        arm,
        room,
        straight_in,
        h_pill: (h_pill_w, h_pill_h, h_y),
        v_pill: (v_pill_w, v_pill_h, v_y),
        pill_long,
        pill_short,
        halo,
    }
}

/// Paints the corner brackets and side pills (halo and white passes) into the template
/// surface laid out by `t` at `opacity` (`0.0` to `1.0`).
pub fn paint_selection_handles(p: &mut Painter<'_>, t: &HandlesTemplate, opacity: f32) {
    if opacity <= 0.0 {
        return;
    }
    let dark = faded(HALO, opacity);
    let white = faded(WHITE, opacity);
    let arm = t.arm;
    let thick = t.thick;
    let halo = t.halo;
    if t.brackets_shown {
        let fit = |side: f32| {
            if side / 2.0 - arm < thick {
                (side / 2.0 + thick / 2.0).min(side)
            } else {
                arm
            }
        };
        for (dx, width, color) in [(0, thick + 2.0 * halo, dark), (t.corner_box, thick, white)] {
            let tw = t.window.translate(dx, 0);
            let line = selection_outline_line(tw, t.outline_width, t.thin);
            let (arm_x, arm_y) = (fit(line.right - line.left), fit(line.bottom - line.top));
            let brackets = [
                (line.left, line.top, 1.0, 1.0),
                (line.right, line.top, -1.0, 1.0),
                (line.right, line.bottom, -1.0, -1.0),
                (line.left, line.bottom, 1.0, -1.0),
            ]
            .map(|(x, y, sx, sy)| {
                [
                    PointF {
                        x,
                        y: y + sy * arm_y,
                    },
                    PointF { x, y },
                    PointF {
                        x: x + sx * arm_x,
                        y,
                    },
                ]
            });
            let slices: [&[PointF]; 4] = [&brackets[0], &brackets[1], &brackets[2], &brackets[3]];
            if let Some(geom) = p.build_polylines(&slices, false) {
                p.stroke_path_round(&geom, width, color);
            }
        }
    }
    let edge_phase = t.inset_f.rem_euclid(1.0);
    let (hw, hh, hy) = t.h_pill;
    for slot in 0..4i32 {
        let is_white = slot >= 2;
        let odd = (slot % 2) != 0;
        let cx = (slot * hw + hw / 2) as f32 + if odd { 0.5 } else { 0.0 };
        let cy = (hy + hh / 2) as f32 + edge_phase;
        let r = RectF {
            left: cx - t.pill_long / 2.0,
            top: cy - t.pill_short / 2.0,
            right: cx + t.pill_long / 2.0,
            bottom: cy + t.pill_short / 2.0,
        };
        if is_white {
            p.fill_round_rect(r, t.pill_short / 2.0, white);
        } else {
            p.fill_round_rect(r.grow(halo), t.pill_short / 2.0 + halo, dark);
        }
    }
    let (vw, vh, vy) = t.v_pill;
    for slot in 0..4i32 {
        let is_white = slot >= 2;
        let odd = (slot % 2) != 0;
        let cx = (slot * vw + vw / 2) as f32 + edge_phase;
        let cy = (vy + vh / 2) as f32 + if odd { 0.5 } else { 0.0 };
        let r = RectF {
            left: cx - t.pill_short / 2.0,
            top: cy - t.pill_long / 2.0,
            right: cx + t.pill_short / 2.0,
            bottom: cy + t.pill_long / 2.0,
        };
        if is_white {
            p.fill_round_rect(r, t.pill_short / 2.0, white);
        } else {
            p.fill_round_rect(r.grow(halo), t.pill_short / 2.0 + halo, dark);
        }
    }
}

/// The handle pieces of [`selection_handle_pieces`]: eight halo pieces (four corners, then
/// top, bottom, left and right side pills or tiny-rect bridges) drawn below the dashed white
/// line, and eight matching white pieces drawn above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionHandlePieces {
    /// Four corner halos and four pill/bridge halos (below the dashed white outline).
    pub halo: [LinePiece; 8],
    /// Four corner whites and four pill/bridge whites (above the dashed white outline).
    pub white: [LinePiece; 8],
}

/// Computes the 8 halo and 8 white pieces of template `t` for `rect` (window pixels),
/// matching [`paint_frame`]'s corner brackets and side pills without overlapping pieces.
pub fn selection_handle_pieces(t: &HandlesTemplate, rect: Rect) -> SelectionHandlePieces {
    let empty = LinePiece {
        clip: Rect::default(),
        scale: (1, 1),
        offset: (0, 0),
    };
    if rect.is_empty() {
        return SelectionHandlePieces {
            halo: [empty; 8],
            white: [empty; 8],
        };
    }
    let (w, h) = (rect.width() as i32, rect.height() as i32);
    let line = selection_outline_line(rect, t.outline_width, t.thin);
    let line_w = (line.right - line.left).max(0.0);
    let line_h = (line.bottom - line.top).max(0.0);
    let apart_x = line_w / 2.0 - t.arm >= t.thick;
    let apart_y = line_h / 2.0 - t.arm >= t.thick;
    let (l, tp, r, b) = (rect.left, rect.top, rect.right, rect.bottom);
    let tw = t.window;
    let o = t.out;
    let exact_x = t.exact_x && w == tw.width() as i32;
    let exact_y = t.exact_y && h == tw.height() as i32;

    // Corner inward reach along each axis: full `corner_in` when apart; when corners meet
    // on a tiny rectangle, split at the midpoint (clamped to the straight segment so a
    // middle bridge fills any remaining pixels up to `2 * (arm + thick)`).
    let split = |side: i32, apart: bool| -> (i32, i32, i32) {
        if apart {
            let a = t.corner_in.min(side / 2).max(0);
            let b = t.corner_in.min(side - a).max(0);
            (a, b, 0)
        } else {
            let cap = if t.straight_in > 0 {
                t.straight_in
            } else {
                t.corner_in
            };
            let a = (side / 2).min(cap).max(0);
            let b = (side - a).min(cap).max(0);
            (a, b, (side - a - b).max(0))
        }
    };
    let (left_in, right_in, bridge_x) = split(w, apart_x);
    let (top_in, bot_in, bridge_y) = split(h, apart_y);

    let pass = |white: bool| -> [LinePiece; 8] {
        let dx_box = if white { t.corner_box } else { 0 };
        let c = |left: i32, top: i32, right: i32, bottom: i32, ox: i32, oy: i32| {
            if !t.brackets_shown || left >= right || top >= bottom {
                empty
            } else {
                LinePiece {
                    clip: Rect {
                        left: left + dx_box,
                        top,
                        right: right + dx_box,
                        bottom,
                    },
                    scale: (1, 1),
                    offset: (ox - dx_box, oy),
                }
            }
        };
        let (tl, tr, bl, br) = match (exact_x, exact_y) {
            (true, true) => (
                c(
                    tw.left - o,
                    tw.top - o,
                    tw.right + o,
                    tw.bottom + o,
                    l - tw.left,
                    tp - tw.top,
                ),
                empty,
                empty,
                empty,
            ),
            (true, false) => (
                c(
                    tw.left - o,
                    tw.top - o,
                    tw.right + o,
                    tw.top + top_in,
                    l - tw.left,
                    tp - tw.top,
                ),
                empty,
                c(
                    tw.left - o,
                    tw.bottom - bot_in,
                    tw.right + o,
                    tw.bottom + o,
                    l - tw.left,
                    b - tw.bottom,
                ),
                empty,
            ),
            (false, true) => (
                c(
                    tw.left - o,
                    tw.top - o,
                    tw.left + left_in,
                    tw.bottom + o,
                    l - tw.left,
                    tp - tw.top,
                ),
                c(
                    tw.right - right_in,
                    tw.top - o,
                    tw.right + o,
                    tw.bottom + o,
                    r - tw.right,
                    tp - tw.top,
                ),
                empty,
                empty,
            ),
            (false, false) => (
                c(
                    tw.left - o,
                    tw.top - o,
                    tw.left + left_in,
                    tw.top + top_in,
                    l - tw.left,
                    tp - tw.top,
                ),
                c(
                    tw.right - right_in,
                    tw.top - o,
                    tw.right + o,
                    tw.top + top_in,
                    r - tw.right,
                    tp - tw.top,
                ),
                c(
                    tw.left - o,
                    tw.bottom - bot_in,
                    tw.left + left_in,
                    tw.bottom + o,
                    l - tw.left,
                    b - tw.bottom,
                ),
                c(
                    tw.right - right_in,
                    tw.bottom - bot_in,
                    tw.right + o,
                    tw.bottom + o,
                    r - tw.right,
                    b - tw.bottom,
                ),
            ),
        };

        let (hw, hh, hy) = t.h_pill;
        let (vw, vh, vy) = t.v_pill;
        let base_slot = if white { 2 } else { 0 };
        let h_pill_at = |line_y: f32| -> LinePiece {
            let odd = (l + r).rem_euclid(2) != 0;
            let slot = base_slot + i32::from(odd);
            let cell_x = slot * hw;
            let cx_int = cell_x + hw / 2;
            let cy_int = hy + hh / 2;
            let mid_x_floor = (l + r).div_euclid(2);
            let y_floor = line_y.floor() as i32;
            LinePiece {
                clip: Rect {
                    left: cell_x,
                    top: hy,
                    right: cell_x + hw,
                    bottom: hy + hh,
                },
                scale: (1, 1),
                offset: (mid_x_floor - cx_int, y_floor - cy_int),
            }
        };
        let v_pill_at = |line_x: f32| -> LinePiece {
            let odd = (tp + b).rem_euclid(2) != 0;
            let slot = base_slot + i32::from(odd);
            let cell_x = slot * vw;
            let cx_int = cell_x + vw / 2;
            let cy_int = vy + vh / 2;
            let x_floor = line_x.floor() as i32;
            let mid_y_floor = (tp + b).div_euclid(2);
            LinePiece {
                clip: Rect {
                    left: cell_x,
                    top: vy,
                    right: cell_x + vw,
                    bottom: vy + vh,
                },
                scale: (1, 1),
                offset: (x_floor - cx_int, mid_y_floor - cy_int),
            }
        };

        let (top_mid, bot_mid) = if line_w >= t.room {
            (h_pill_at(line.top), h_pill_at(line.bottom))
        } else if !exact_x && t.brackets_shown && !apart_x && bridge_x > 0 && t.straight_in > 0 {
            let sx = tw.left + t.straight_in - 1 + dx_box;
            if exact_y {
                let full_b = LinePiece {
                    clip: Rect {
                        left: sx,
                        top: tw.top - o,
                        right: sx + 1,
                        bottom: tw.bottom + o,
                    },
                    scale: (bridge_x, 1),
                    offset: (l + left_in - sx * bridge_x, tp - tw.top),
                };
                (full_b, empty)
            } else {
                let top_b = LinePiece {
                    clip: Rect {
                        left: sx,
                        top: tw.top - o,
                        right: sx + 1,
                        bottom: tw.top + top_in,
                    },
                    scale: (bridge_x, 1),
                    offset: (l + left_in - sx * bridge_x, tp - tw.top),
                };
                let bot_b = LinePiece {
                    clip: Rect {
                        left: sx,
                        top: tw.bottom - bot_in,
                        right: sx + 1,
                        bottom: tw.bottom + o,
                    },
                    scale: (bridge_x, 1),
                    offset: (l + left_in - sx * bridge_x, b - tw.bottom),
                };
                (top_b, bot_b)
            }
        } else {
            (empty, empty)
        };

        let (left_mid, right_mid) = if line_h >= t.room {
            (v_pill_at(line.left), v_pill_at(line.right))
        } else if !exact_y && t.brackets_shown && !apart_y && bridge_y > 0 && t.straight_in > 0 {
            let sy = tw.top + t.straight_in - 1;
            if exact_x {
                let full_b = LinePiece {
                    clip: Rect {
                        left: tw.left - o + dx_box,
                        top: sy,
                        right: tw.right + o + dx_box,
                        bottom: sy + 1,
                    },
                    scale: (1, bridge_y),
                    offset: (l - tw.left - dx_box, tp + top_in - sy * bridge_y),
                };
                (full_b, empty)
            } else {
                let left_b = LinePiece {
                    clip: Rect {
                        left: tw.left - o + dx_box,
                        top: sy,
                        right: tw.left + left_in + dx_box,
                        bottom: sy + 1,
                    },
                    scale: (1, bridge_y),
                    offset: (l - tw.left - dx_box, tp + top_in - sy * bridge_y),
                };
                let right_b = LinePiece {
                    clip: Rect {
                        left: tw.right - right_in + dx_box,
                        top: sy,
                        right: tw.right + o + dx_box,
                        bottom: sy + 1,
                    },
                    scale: (1, bridge_y),
                    offset: (r - tw.right - dx_box, tp + top_in - sy * bridge_y),
                };
                (left_b, right_b)
            }
        } else {
            (empty, empty)
        };

        [tl, tr, bl, br, top_mid, bot_mid, left_mid, right_mid]
    };

    SelectionHandlePieces {
        halo: pass(false),
        white: pass(true),
    }
}

/// Layout of the small lazy virtual surface holding the magnetic snap edge 3-slice strips
/// (composited below white handles) and the active snapped corner's accent bracket arm(s)
/// (composited above white handles).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionSnapTemplate {
    /// Surface dimensions in physical pixels (constant for a given `(scale, thin)` so pulse
    /// and slide updates never reallocate the virtual surface).
    pub size: Size,
    scale_percent: u32,
    thin: bool,
    outline_w: f32,
    edge_pad: i32,
    cap_in: i32,
    /// Vertical strip cell `[0..v_w, 0..v_len]` (`exact_y` clamps `v_len` to tiny heights).
    v_w: i32,
    v_len: i32,
    exact_y: bool,
    /// Horizontal strip cell `[0..h_len, h_y..h_y + h_h]` (`exact_x` clamps `h_len` to tiny widths).
    h_y: i32,
    h_h: i32,
    h_len: i32,
    exact_x: bool,
    /// Active snapped corner accent bracket cell.
    b_cell: Rect,
    b_pad: i32,
    thick: f32,
    brackets_shown: bool,
    arm_x: f32,
    arm_y: f32,
    east: bool,
    south: bool,
    has_x: bool,
    has_y: bool,
    /// Subpixel phase `[0, 1)` of the snapped corner vertex (`cx_f.fract()`, `cy_f.fract()`).
    cx_frac: f32,
    cy_frac: f32,
    accent: [u8; 4],
    fade: u8,
    pulse: u8,
    handle_opacity: f32,
}

impl SelectionSnapTemplate {
    /// Exact bit-equality look key so [`crate::SelectionLine`] repaints the snap template only
    /// when painted pixels actually change (never during steady slides along a snapped edge).
    pub(crate) fn look_key(&self) -> impl Eq + Copy {
        (
            (self.scale_percent, self.thin, self.v_len, self.h_len),
            (
                self.brackets_shown,
                self.arm_x.to_bits(),
                self.arm_y.to_bits(),
            ),
            (self.east, self.south, self.has_x, self.has_y),
            (self.cx_frac.to_bits(), self.cy_frac.to_bits()),
            (
                self.accent,
                self.fade,
                self.pulse,
                self.handle_opacity.to_bits(),
            ),
        )
    }
}

/// Pieces produced by [`selection_snap_pieces`]: 6 edge pieces (3 vertical `[top, mid, bot]`
/// then 3 horizontal `[left, mid, right]`) placed below the white handles, and 1 accent
/// corner bracket piece placed above the white handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionSnapPieces {
    /// Luminous snapped edge 3-slices (vertical 0..3, horizontal 3..6), below white handles.
    pub edges: [LinePiece; 6],
    /// Snapped corner accent bracket arm(s), above white handles.
    pub bracket: LinePiece,
}

/// Computes the [`SelectionSnapTemplate`] for `view` (must have `view.snap.is_some()` and
/// `view.handles`) at `scale_percent`.
pub fn selection_snap_template(
    scale_percent: u32,
    view: &SelectionLineView,
) -> Option<SelectionSnapTemplate> {
    let snap = view.snap?;
    if !view.handles || view.rect.is_empty() {
        return None;
    }
    let guides = snap.guides;
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 || guides.is_point() {
        return None;
    }
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let marks = selection_marks_style(scale_percent, view.thin);
    let outline_w = px(OUTLINE_DIP).max(1.0);
    let outline_w_i = outline_w as i32;
    let edge_pad = ((outline_w + px(8.5)) / 2.0).ceil() as i32 + 2;
    let cap_in = (outline_w / 2.0).ceil() as i32 + 2;
    let max_strip_len = 2 * cap_in + 4;
    let v_w = 2 * edge_pad + outline_w_i;
    let h_h = v_w;
    let (rw, rh) = (view.rect.width() as i32, view.rect.height() as i32);
    let exact_x = rw < max_strip_len;
    let exact_y = rh < max_strip_len;
    let v_len = if exact_y { rh } else { max_strip_len };
    let h_len = if exact_x { rw } else { max_strip_len };

    let thick = px(BRACKET_DIP);
    let grown = px(BRACKET_ARM_DIP) * view.handle_grow.clamp(0.0, 1.0);
    let brackets_shown = grown >= 0.5 && view.handle_opacity > 0.0;
    let arm = (grown - thick / 2.0).max(0.0);
    let max_arm = (px(BRACKET_ARM_DIP) - thick / 2.0).max(0.0);
    let line = selection_outline_line(view.rect, marks.width, view.thin);
    let fit = |side: f32| {
        if side / 2.0 - arm < thick {
            (side / 2.0 + thick / 2.0).min(side)
        } else {
            arm
        }
    };
    let arm_x = fit((line.right - line.left).max(0.0));
    let arm_y = fit((line.bottom - line.top).max(0.0));
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let cx_f = if east { line.right } else { line.left };
    let cy_f = if south { line.bottom } else { line.top };
    let cx_frac = cx_f - cx_f.floor();
    let cy_frac = cy_f - cy_f.floor();

    let b_pad = (thick / 2.0).ceil() as i32 + 3;
    let b_side = 2 * b_pad + max_arm.ceil() as i32 + 2;
    let h_y = max_strip_len + 2;
    let b_y = h_y + h_h + 2;
    let b_cell = Rect {
        left: 0,
        top: b_y,
        right: b_side,
        bottom: b_y + b_side,
    };
    let total_w = v_w.max(max_strip_len).max(b_side).max(1) as u32;
    let total_h = b_cell.bottom.max(1) as u32;

    Some(SelectionSnapTemplate {
        size: Size {
            w: total_w,
            h: total_h,
        },
        scale_percent,
        thin: view.thin,
        outline_w,
        edge_pad,
        cap_in,
        v_w,
        v_len,
        exact_y,
        h_y,
        h_h,
        h_len,
        exact_x,
        b_cell,
        b_pad,
        thick,
        brackets_shown,
        arm_x,
        arm_y,
        east,
        south,
        has_x: guides.x.is_some(),
        has_y: guides.y.is_some(),
        cx_frac,
        cy_frac,
        accent: snap.accent,
        fade: guides.fade,
        pulse: guides.pulse,
        handle_opacity: view.handle_opacity,
    })
}

/// Paints the luminous snapped edge 3-slice strips and the active snapped corner's accent
/// bracket arm(s) into the virtual surface laid out by `t`.
pub fn paint_selection_snap(p: &mut Painter<'_>, t: &SelectionSnapTemplate) {
    let px = |dip: f32| dip_to_px(dip, t.scale_percent) as f32;
    let fade = f32::from(t.fade) / 255.0;
    let pulse = f32::from(t.pulse) / 255.0;
    let [b, g, red, _] = t.accent;
    let alpha_u8 = |a: f32| (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    let accent_at = |a: f32| [b, g, red, alpha_u8(a * fade)];
    let outline_w = t.outline_w;
    let outline_w_i = outline_w as i32;

    let paint_edge = |p: &mut Painter<'_>, a: PointF, z: PointF| {
        let bloom_layers = [
            (outline_w + px(5.5 + 3.0 * pulse), 0.10 + 0.10 * pulse),
            (outline_w + px(3.0 + 1.5 * pulse), 0.22 + 0.14 * pulse),
            (outline_w + px(1.2), 0.36 + 0.12 * pulse),
        ];
        for (w, a_val) in bloom_layers {
            p.line(a, z, w, accent_at(a_val));
        }
        p.line(
            a,
            z,
            outline_w + px(1.0).max(1.0),
            [0, 0, 0, alpha_u8(0.22 * fade)],
        );
        p.line(a, z, outline_w, accent_at(1.0));
        if pulse > 0.02 {
            p.line(
                a,
                z,
                px(1.0).max(1.0),
                [0xff, 0xff, 0xff, alpha_u8(0.55 * pulse * fade)],
            );
        }
    };

    if t.has_x && t.v_len > 0 {
        let v_clip = RectF::from(Rect {
            left: 0,
            top: 0,
            right: t.v_w,
            bottom: t.v_len,
        });
        let v_rect = Rect {
            left: t.edge_pad,
            top: 0,
            right: t.edge_pad + outline_w_i,
            bottom: t.v_len,
        };
        let v_line = inset(RectF::from(v_rect), outline_w / 2.0);
        let tx = t.edge_pad as f32 + outline_w / 2.0;
        p.clip(v_clip, |p| {
            paint_edge(
                p,
                PointF {
                    x: tx,
                    y: v_line.top,
                },
                PointF {
                    x: tx,
                    y: v_line.bottom,
                },
            );
        });
    }

    if t.has_y && t.h_len > 0 {
        let h_clip = RectF::from(Rect {
            left: 0,
            top: t.h_y,
            right: t.h_len,
            bottom: t.h_y + t.h_h,
        });
        let h_rect = Rect {
            left: 0,
            top: t.h_y + t.edge_pad,
            right: t.h_len,
            bottom: t.h_y + t.edge_pad + outline_w_i,
        };
        let h_line = inset(RectF::from(h_rect), outline_w / 2.0);
        let ty = (t.h_y + t.edge_pad) as f32 + outline_w / 2.0;
        p.clip(h_clip, |p| {
            paint_edge(
                p,
                PointF {
                    x: h_line.left,
                    y: ty,
                },
                PointF {
                    x: h_line.right,
                    y: ty,
                },
            );
        });
    }

    if t.brackets_shown {
        let ax = if t.east {
            t.b_cell.right - t.b_pad
        } else {
            t.b_cell.left + t.b_pad
        };
        let ay = if t.south {
            t.b_cell.bottom - t.b_pad
        } else {
            t.b_cell.top + t.b_pad
        };
        let vx = ax as f32 + t.cx_frac;
        let vy = ay as f32 + t.cy_frac;
        let sx = if t.east { -1.0 } else { 1.0 };
        let sy = if t.south { -1.0 } else { 1.0 };
        let snap_alpha = t.handle_opacity * fade;
        let color = faded(t.accent, snap_alpha);
        let corner = PointF { x: vx, y: vy };
        p.clip(RectF::from(t.b_cell), |p| {
            if t.has_x {
                p.round_line(
                    PointF {
                        x: vx,
                        y: vy + sy * t.arm_y,
                    },
                    corner,
                    t.thick,
                    color,
                );
            }
            if t.has_y {
                p.round_line(
                    corner,
                    PointF {
                        x: vx + sx * t.arm_x,
                        y: vy,
                    },
                    t.thick,
                    color,
                );
            }
        });
    }
}

/// Computes the 6 snapped edge pieces (below white handles) and 1 accent corner bracket piece
/// (above white handles) for `rect` (window pixels) from template `t`.
pub fn selection_snap_pieces(t: &SelectionSnapTemplate, rect: Rect) -> SelectionSnapPieces {
    let empty = LinePiece {
        clip: Rect::default(),
        scale: (1, 1),
        offset: (0, 0),
    };
    if rect.is_empty() {
        return SelectionSnapPieces {
            edges: [empty; 6],
            bracket: empty,
        };
    }
    let outline_w_i = t.outline_w as i32;
    let (rw, rh) = (rect.width() as i32, rect.height() as i32);
    let mut edges = [empty; 6];

    if t.has_x {
        let ex = if t.east {
            rect.right - outline_w_i
        } else {
            rect.left
        };
        let ox = ex - t.edge_pad;
        if t.exact_y && rh == t.v_len {
            edges[0] = LinePiece {
                clip: Rect {
                    left: 0,
                    top: 0,
                    right: t.v_w,
                    bottom: t.v_len,
                },
                scale: (1, 1),
                offset: (ox, rect.top),
            };
        } else {
            let top_in = t.cap_in.min(rh / 2).max(0);
            let bot_in = t.cap_in.min(rh - top_in).max(0);
            let mid = (rh - top_in - bot_in).max(0);
            if top_in > 0 {
                edges[0] = LinePiece {
                    clip: Rect {
                        left: 0,
                        top: 0,
                        right: t.v_w,
                        bottom: top_in,
                    },
                    scale: (1, 1),
                    offset: (ox, rect.top),
                };
            }
            if mid > 0 {
                let sy = t.cap_in;
                edges[1] = LinePiece {
                    clip: Rect {
                        left: 0,
                        top: sy,
                        right: t.v_w,
                        bottom: sy + 1,
                    },
                    scale: (1, mid),
                    offset: (ox, rect.top + top_in - sy * mid),
                };
            }
            if bot_in > 0 {
                edges[2] = LinePiece {
                    clip: Rect {
                        left: 0,
                        top: t.v_len - bot_in,
                        right: t.v_w,
                        bottom: t.v_len,
                    },
                    scale: (1, 1),
                    offset: (ox, rect.bottom - t.v_len),
                };
            }
        }
    }

    if t.has_y {
        let ey = if t.south {
            rect.bottom - outline_w_i
        } else {
            rect.top
        };
        let oy = ey - (t.h_y + t.edge_pad);
        if t.exact_x && rw == t.h_len {
            edges[3] = LinePiece {
                clip: Rect {
                    left: 0,
                    top: t.h_y,
                    right: t.h_len,
                    bottom: t.h_y + t.h_h,
                },
                scale: (1, 1),
                offset: (rect.left, oy),
            };
        } else {
            let left_in = t.cap_in.min(rw / 2).max(0);
            let right_in = t.cap_in.min(rw - left_in).max(0);
            let mid = (rw - left_in - right_in).max(0);
            if left_in > 0 {
                edges[3] = LinePiece {
                    clip: Rect {
                        left: 0,
                        top: t.h_y,
                        right: left_in,
                        bottom: t.h_y + t.h_h,
                    },
                    scale: (1, 1),
                    offset: (rect.left, oy),
                };
            }
            if mid > 0 {
                let sx = t.cap_in;
                edges[4] = LinePiece {
                    clip: Rect {
                        left: sx,
                        top: t.h_y,
                        right: sx + 1,
                        bottom: t.h_y + t.h_h,
                    },
                    scale: (mid, 1),
                    offset: (rect.left + left_in - sx * mid, oy),
                };
            }
            if right_in > 0 {
                edges[5] = LinePiece {
                    clip: Rect {
                        left: t.h_len - right_in,
                        top: t.h_y,
                        right: t.h_len,
                        bottom: t.h_y + t.h_h,
                    },
                    scale: (1, 1),
                    offset: (rect.right - t.h_len, oy),
                };
            }
        }
    }

    let bracket = if t.brackets_shown {
        let marks = selection_marks_style(t.scale_percent, t.thin);
        let line = selection_outline_line(rect, marks.width, t.thin);
        let cx_f = if t.east { line.right } else { line.left };
        let cy_f = if t.south { line.bottom } else { line.top };
        let cx_floor = cx_f.floor() as i32;
        let cy_floor = cy_f.floor() as i32;
        let ax = if t.east {
            t.b_cell.right - t.b_pad
        } else {
            t.b_cell.left + t.b_pad
        };
        let ay = if t.south {
            t.b_cell.bottom - t.b_pad
        } else {
            t.b_cell.top + t.b_pad
        };
        LinePiece {
            clip: t.b_cell,
            scale: (1, 1),
            offset: (cx_floor - ax, cy_floor - ay),
        }
    } else {
        empty
    };

    SelectionSnapPieces { edges, bracket }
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

/// Paints a single already-clipped dirty `part` (virtual-desktop pixels) into an underlay
/// surface using a precomputed [`UnderlayPrep`].
pub(crate) fn paint_underlay_part(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    part: Rect,
    prep: &UnderlayPrep<'_>,
) {
    paint_underlay_in(p, frozen_part, view, Some(part), prep);
}

fn paint_underlay_in(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    only: Option<Rect>,
    prep: &UnderlayPrep<'_>,
) {
    p.clear([0, 0, 0, 0]);
    if view.exiting || !underlay_owns_markup(view.markup.extractor.as_ref()) {
        return;
    }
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
    let place = |origin: Point| ViewTransform {
        scale: 1.0,
        offset: PointF {
            x: origin.x as f32,
            y: origin.y as f32,
        },
    };
    p.clip(RectF::from(area), |p| {
        if let Some((g, opacity)) = &view.motion.words_ghost {
            let at = place(g.origin);
            let (words, accent) = (&*g.words, view.accent);
            paint_text_highlights(
                p, words, &g.lines, g.selected, g.hovered, at, accent, true, *opacity,
            );
        }
        if let Some(t) = &view.markup.text {
            let opacity = view.motion.words_fade.unwrap_or(1.0);
            let at = place(t.origin);
            let accent = view.accent;
            paint_text_highlights(
                p, t.words, t.lines, t.selected, t.hovered, at, accent, true, opacity,
            );
        }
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
    let at = Point {
        x: view.monitor.left,
        y: view.monitor.top,
    };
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
        let place = |origin: Point| ViewTransform {
            scale: 1.0,
            offset: PointF {
                x: origin.x as f32,
                y: origin.y as f32,
            },
        };
        let faint = lines.is_none();
        p.clip(RectF::from(area), |p| {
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
    let under = Under {
        image: frozen_part,
        origin: Point {
            x: view.monitor.left,
            y: view.monitor.top,
        },
        backdrop: view.backdrop,
        dim: view.dim,
        hole: hole.points(),
    };
    let under = view.transparency.then_some(&under);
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
            let px = |dip: f32| dip_to_px(dip, scale) as f32;
            let marks = Marks {
                width: px(OUTLINE_DIP).max(1.0),
                halo: px(HALO_DIP).max(1.0),
                dashes: OUTLINE_DASHES,
            };
            let line = inset(RectF::from(r), marks.width / 2.0);
            if handles {
                let look = FrameLook {
                    outline: Some(Outline {
                        opacity: fade,
                        ..Outline::DASHED
                    }),
                    grow: 0.35 + 0.65 * fade,
                    handles: fade,
                };
                paint_frame(p, line, &marks, &px, look, None);
            } else {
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
                let slide = dip_to_px(TOOLBAR_SLIDE_DIP, ghost.scale_percent) as f32;
                let dy = -((1.0 - e.slide.clamp(0.0, 1.0)) * slide).round();
                let paint = |p: &mut Painter<'_>| {
                    let settled = Motion::SETTLED;
                    let (dark, accent) = (view.dark, view.accent);
                    paint_bar_moving(p, ghost, dark, accent, None, &settled, view.backdrop, under);
                };
                if e.opacity >= 1.0 {
                    p.translate(0.0, dy, paint);
                } else {
                    p.translate(0.0, dy, |p| {
                        p.opacity_within(RectF::from(reach), e.opacity.clamp(0.0, 1.0), paint);
                    });
                }
            }
        }
        // Combined capture mode's standing mark-up toolbar morphing smoothly into the
        // counting record bar's exact rectangle.
        if let Some(morph) = &view.motion.record_morph {
            let reach = dip_to_px(BAR_REACH_DIP, morph.to.scale_percent);
            if touches(grow_px(outer(morph.panel()), reach)) {
                paint_record_morph(p, morph, view.dark, view.accent, view.backdrop, under);
            }
        }
        // A standing toolbar sliding back into the selection and fading out during exit.
        if let Some((ghost, e)) = &view.motion.toolbar_ghost
            && e.opacity > 0.0
            && touches(grow_px(
                ghost.rect,
                dip_to_px(BAR_REACH_DIP, ghost.scale_percent),
            ))
        {
            let dy = toolbar_offset(ghost, drawing_clip(shape), e.slide);
            let reach = RectF::from(grow_px(
                ghost.rect,
                dip_to_px(BAR_REACH_DIP, ghost.scale_percent),
            ));
            p.translate(0.0, dy, |p| {
                p.opacity_within(reach, e.opacity, |p| {
                    let settled = Motion::SETTLED;
                    let (dark, accent) = (view.dark, view.accent);
                    paint_bar_moving(p, ghost, dark, accent, None, &settled, view.backdrop, under);
                });
            });
        }
        return;
    }

    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let accent = view.accent;
    let thin = extractor.is_some();
    let marks = if thin {
        Marks {
            width: 1.0,
            // A pixel's dark edge either side, as thin as the line.
            halo: 1.0,
            dashes: Dashes {
                dash: px(THIN_DASH_DIP).max(1.0),
                gap: px(THIN_GAP_DIP).max(1.0),
                offset: 0.0,
            },
        }
    } else {
        Marks {
            width: px(OUTLINE_DIP).max(1.0),
            halo: px(HALO_DIP).max(1.0),
            dashes: OUTLINE_DASHES,
        }
    };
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
    let shadow_opacity = if view.dim > 0.0 {
        (view.dim / dim_for_theme(view.dark)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let shadow_reach = dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale);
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
                let line = if thin {
                    RectF::from(r).grow(marks.width / 2.0)
                } else {
                    inset(RectF::from(r), marks.width / 2.0)
                };
                if shadow_opacity > 0.0 {
                    p.glow_around_rect(
                        r,
                        shadow_reach,
                        &CUTOUT_SHADOW_STOPS,
                        DIM_RGB,
                        shadow_opacity,
                    );
                }
                if handles {
                    let snap = view
                        .markup
                        .snap_guides
                        .filter(|g| !g.is_point() && g.fade > 0)
                        .map(|g| (r, g, accent));
                    paint_frame(p, line, &marks, &px, FrameLook::of(&moving), snap);
                } else {
                    marks.rect(p, line);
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
        if touches(grow_px(outer(at), reach)) {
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
    // The frozen picture's top-left, for the magnifier's cells read from it.
    let picture_origin = Point {
        x: view.monitor.left,
        y: view.monitor.top,
    };
    let hint = view
        .markup
        .hint
        .filter(|_| hint_area(view).is_some_and(touches));
    let hint_opacity = view.motion.hint_fade.unwrap_or(1.0);
    // QR chips that went fade out ([`crate::TIP`]), under those shown.
    if let Some((ghost, opacity)) = &view.motion.chips_ghost {
        for chip in ghost.iter().filter(|chip| touches(chip_area(chip))) {
            let bounds = RectF::from(chip_area(chip));
            p.opacity_within(bounds, *opacity, |p| {
                let fades = &view.motion.copy_fades;
                let (dark, backdrop) = (view.dark, view.backdrop);
                paint_chip_in(p, chip, None, dark, accent, backdrop, under, fades);
            });
        }
    }
    if !view.exiting
        && let Some(c) = &view.markup.chips
    {
        if let Some(code) = c.outline.filter(|_| !c.chips.is_empty())
            && touches(outline_area(code, scale))
        {
            let w = px(CODE_OUTLINE_DIP).max(1.0);
            p.stroke_rect(RectF::from(code).grow(w / 2.0), w, accent);
        }
        // They fade in as a whole, each in a layer, opaque once in.
        let fade = view.motion.chips_fade;
        for chip in c.chips.iter().filter(|chip| touches(chip_area(chip))) {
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
    if !bar_areas(view).into_iter().flatten().any(touches) {
        if let Some(m) = magnifier {
            m.paint(
                p,
                Some((frozen_part, picture_origin)),
                view.dark,
                view.backdrop,
            );
        }
        if let Some(l) = lens {
            l.paint(
                p,
                Some((frozen_part, picture_origin)),
                view.dark,
                view.backdrop,
            );
        }
        if let Some(t) = hint {
            paint_hint_with(
                p,
                t,
                view.dark,
                view.accent,
                scale,
                hint_opacity,
                view.backdrop,
                under,
            );
        }
        return;
    }

    let m = view.motion;
    let bar_reach = dip_to_px(BAR_REACH_DIP, view.bar.scale_percent);
    let main_bar_touches = (!m.bar_away
        && (touches(grow_px(
            m.bar_morph
                .as_ref()
                .filter(|mo| mo.of(view.bar))
                .map_or(view.bar.rect, |mo| outer(mo.panel(view.bar))),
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
    // A toolbar that went fades out, sliding back to the selection's side.
    if let Some((ghost, e)) = &m.toolbar_ghost
        && e.opacity > 0.0
        && touches(grow_px(
            ghost.rect,
            dip_to_px(BAR_REACH_DIP, ghost.scale_percent),
        ))
    {
        let dy = toolbar_offset(ghost, drawing_clip(shape), e.slide);
        let reach = RectF::from(grow_px(
            ghost.rect,
            dip_to_px(BAR_REACH_DIP, ghost.scale_percent),
        ));
        p.translate(0.0, dy, |p| {
            p.opacity_within(reach, e.opacity, |p| {
                paint_bar_moving(
                    p,
                    ghost,
                    view.dark,
                    accent,
                    None,
                    &Motion::SETTLED,
                    view.backdrop,
                    under,
                );
            });
        });
    }
    if let Some(strip) = view.strip {
        let strip_reach = dip_to_px(BAR_REACH_DIP, strip.scale_percent);
        if let Some(morph) = &m.toolbar_morph {
            if touches(grow_px(outer(morph.panel(strip)), strip_reach)) {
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
        m.paint(
            p,
            Some((frozen_part, picture_origin)),
            view.dark,
            view.backdrop,
        );
    }
    if let Some(l) = lens {
        l.paint(
            p,
            Some((frozen_part, picture_origin)),
            view.dark,
            view.backdrop,
        );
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
    if let Some(t) = hint {
        paint_hint_with(
            p,
            t,
            view.dark,
            view.accent,
            scale,
            hint_opacity,
            view.backdrop,
            under,
        );
    }
}

/// How far a selected freeform shape's outline paints from its line, in pixels at `scale`
/// percent: the lift shadow round it ([`CUTOUT_SHADOW_REACH_DIP`]), the dark edge's round
/// joins and the white line's mitres ([`Marks::path_reach`], of the widest marks), and the
/// smoothed edge of the dim painted round the shape, with a pixel of room.
fn path_marks_reach(scale: u32) -> f32 {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let widest = Marks {
        width: px(OUTLINE_DIP).max(1.0),
        halo: px(HALO_DIP).max(1.0),
        dashes: OUTLINE_DASHES,
    };
    widest.path_reach().max(marks_reach(scale) as f32) + 1.0
}

/// Edge dim opacity paired with `dim` for theme `dark`: scales proportionally while
/// fading in/out below full theme strength, and adds the vignette boost at or above full
/// strength.
fn vignette_edge(dim: f32, dark: bool) -> f32 {
    let full_center = dim_for_theme(dark);
    if dim <= 0.0 {
        0.0
    } else if dim < full_center {
        dim_edge(full_center) * (dim / full_center)
    } else {
        dim_edge(dim)
    }
}

/// Linearly interpolates [`CUTOUT_SHADOW_STOPS`] at normalized distance `t` in `0.0..=1.0`.
fn cutout_shadow_alpha(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    for pair in CUTOUT_SHADOW_STOPS.windows(2) {
        let ((t0, a0), (t1, a1)) = (pair[0], pair[1]);
        if t <= t1 {
            let span = (t1 - t0).max(f32::EPSILON);
            let u = (t - t0) / span;
            return a0 + (a1 - a0) * u;
        }
    }
    0.0
}

/// Paints the outer cutout lift shadow round a closed freeform polygon in
/// [`CUTOUT_SHADOW_BANDS`] smooth bands out to `reach_px`, compensating each inner band for
/// the outer bands under it.
fn paint_cutout_shadow_polygon(
    p: &mut Painter<'_>,
    points: &[PointF],
    reach_px: f32,
    opacity: f32,
) {
    if reach_px <= 0.0 || opacity <= 0.0 {
        return;
    }
    let mut bands = [(0.0, 0.0); CUTOUT_SHADOW_BANDS];
    for (i, band) in bands.iter_mut().enumerate() {
        let k = CUTOUT_SHADOW_BANDS - i;
        let out_t = k as f32 / CUTOUT_SHADOW_BANDS as f32;
        let mid_t = (k as f32 - 0.5) / CUTOUT_SHADOW_BANDS as f32;
        *band = (reach_px * out_t, cutout_shadow_alpha(mid_t));
    }
    for i in (1..CUTOUT_SHADOW_BANDS).rev() {
        let under = bands[i - 1].1;
        let want = bands[i].1;
        bands[i].1 = 1.0 - (1.0 - want) / (1.0 - under).max(f32::EPSILON);
    }
    p.glow_around_polygon(points, &bands, DIM_RGB, opacity);
}

/// The outline pulse at `strength` (0.0 to 1.0): the glow just outside a rectangle's edge,
/// or along a freeform shape's outline, never inside the selection.
fn paint_glow(p: &mut Painter<'_>, shape: &Shape<'_>, hole: &Hole, scale: u32, strength: f32) {
    const WHITE_RGB: [u8; 3] = [0xff, 0xff, 0xff];
    let px_per_dip = scale as f32 / 100.0;
    match shape {
        Shape::Rect(r, _) | Shape::Window(r) => {
            let reach = dip_to_px(GLOW_REACH_DIP, scale);
            let reach_dip = reach as f32 / px_per_dip;
            let stops = GLOW_SAMPLES_DIP.map(|d| (d / reach_dip, glow_alpha(d)));
            p.glow_around_rect(*r, reach, &stops, WHITE_RGB, strength);
        }
        Shape::Path(..) => {
            // Bands out to evenly spaced distances, each holding the glow's value in the
            // middle of its stretch: widest first, so where they overlap they add up to it.
            let step = GLOW_REACH_DIP / GLOW_BANDS as f32;
            let mut bands = [(0.0, 0.0); GLOW_BANDS];
            for (i, band) in bands.iter_mut().enumerate() {
                let k = GLOW_BANDS - i;
                let (out, mid) = (step * k as f32, step * (k as f32 - 0.5));
                *band = (out * px_per_dip, glow_alpha(mid));
            }
            // A band adds only what the wider ones under it leave: 1 - (1 - a) / (1 - under).
            for i in (1..GLOW_BANDS).rev() {
                let under = bands[i - 1].1;
                let want = bands[i].1;
                bands[i].1 = 1.0 - (1.0 - want) / (1.0 - under).max(f32::EPSILON);
            }
            p.glow_around_polygon(hole.points(), &bands, WHITE_RGB, strength);
        }
        Shape::None | Shape::Drawing(..) => {}
    }
}

/// The glow's alpha at its peak `d` DIPs outside the selection's edge: its layers laid over
/// one another ([`GLOW_LAYERS`], the ring), each a blurred edge.
fn glow_alpha(d: f32) -> f32 {
    let ring = if d < GLOW_RING_DIP {
        GLOW_RING_ALPHA
    } else {
        0.0
    };
    let clear = GLOW_LAYERS
        .iter()
        .fold(1.0 - ring, |clear, &(spread, sigma, alpha)| {
            clear * (1.0 - alpha * normal_above((d - spread) / sigma))
        });
    1.0 - clear
}

/// The share of a standard normal distribution above `z`.
fn normal_above(z: f32) -> f32 {
    0.5 * erfc(z / std::f32::consts::SQRT_2)
}

/// The complementary error function (Abramowitz and Stegun 7.1.26, within 1.5e-7).
fn erfc(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let e = poly * (-x * x).exp();
    if x >= 0.0 { e } else { 2.0 - e }
}

/// How far the outline pulse paints past the selection's edge, in pixels at `scale`.
fn glow_reach(scale: u32) -> i32 {
    dip_to_px(GLOW_REACH_DIP, scale) + 1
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

/// Makes, ahead of time, what the bars' first frames would otherwise make while the user
/// waits: the mode menu's and the More tools menu's blurred backdrops and shadows (for the
/// bar of `view`, with each menu open), the shadows of the Quick markup toolbar, at each
/// of its widths (text tools hidden, off and on), and the magnifier's shadow. Paints nothing. Call it once the
/// overlay shows, on the bar's monitor, with the painter of its window.
///
/// The toolbar's blurred backdrop depends on where the selection ends, so it is still made
/// on the toolbar's first frame (about half a millisecond at 4K on a graphics card,
/// measured 2026-11-22 for a smaller strip).
pub fn prepare_overlay(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    prepare_overlay_with(p, frozen_part, view, RecordAction::Hidden);
}

/// Like [`prepare_overlay`], passing the session's active [`RecordAction`] so combined
/// capture mode warms the exact wider Quick markup toolbar shadows too.
pub fn prepare_overlay_with(
    p: &mut Painter<'_>,
    frozen_part: &Image,
    view: &OverlayView<'_>,
    record: RecordAction,
) {
    let mut bar = view.bar.clone();
    bar.menu.open = true;
    let monitor = Monitor {
        id: MonitorId(0),
        bounds: view.monitor,
        scale_percent: bar.scale_percent,
        hdr: false,
    };
    let strips = [TextTools::Hidden, TextTools::Off, TextTools::On].map(|text| {
        let toolbar = markup_toolbar(
            ToolbarKind::Overlay,
            monitor.scale_percent,
            Tool::Select,
            &default_style(),
            false,
            false,
            text,
            record,
        );
        let at = place_toolbar(
            view.monitor,
            toolbar.rect.size(),
            view.monitor,
            dip_to_px(TOOLBAR_GAP_DIP, monitor.scale_percent),
        );
        toolbar.translate(at.x, at.y)
    });
    let hole = Shape::of(view.selection).hole();
    let under = Under {
        image: frozen_part,
        origin: Point {
            x: view.monitor.left,
            y: view.monitor.top,
        },
        backdrop: view.backdrop,
        dim: view.dim,
        hole: hole.points(),
    };
    let under = view.transparency.then_some(&under);
    let nowhere = RectF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    // Clipped to nothing: the pictures are made, nothing is drawn.
    p.clip(nowhere, |p| {
        let settled = Motion::SETTLED;
        paint_bar_moving(
            p,
            &bar,
            view.dark,
            view.accent,
            None,
            &settled,
            view.backdrop,
            under,
        );
        for strip in &strips {
            paint_bar_moving(
                p,
                strip,
                view.dark,
                view.accent,
                None,
                &settled,
                view.backdrop,
                None,
            );
        }
        // The magnifier while selecting shows from the opening on: its shadow.
        crate::controls::prepare_magnifier(p, monitor.scale_percent, view.dark, view.backdrop);
        // The lens while selecting shows from the opening on (Ctrl held): its shadow.
        crate::controls::prepare_lens(p, monitor.scale_percent, view.dark, view.backdrop);
        // Hints, tooltips, and zone breadcrumbs all share one horizontal 3-slice shadow.
        crate::controls::prepare_hint(p, monitor.scale_percent, view.dark, view.backdrop);
        // The colour picker's bar, with its format menu, over the undimmed screen it shows
        // on: its first frame (entering while the capture bar fades out) then makes nothing.
        let mut picker = crate::controls::color_picker_bar(
            &monitor,
            [0, 0, 0, 0xff],
            crate::controls::ColorFormat::Hex,
            true,
        );
        picker.menu.open = true;
        let clear = Under {
            image: frozen_part,
            origin: Point {
                x: view.monitor.left,
                y: view.monitor.top,
            },
            backdrop: view.backdrop,
            dim: 0.0,
            hole: &[],
        };
        paint_bar_moving(
            p,
            &picker,
            view.dark,
            view.accent,
            None,
            &settled,
            view.backdrop,
            view.transparency.then_some(&clear),
        );
    });
    // Its entrance is painted in a layer, faded: one at its place, fully transparent, so
    // Direct2D has the layer's surface before the first frame needs it. Nothing shows.
    let reach = dip_to_px(BAR_REACH_DIP, monitor.scale_percent);
    p.clip(RectF::from(grow_px(picker_rect(&monitor), reach)), |p| {
        let picker = crate::controls::color_picker_bar(
            &monitor,
            [0, 0, 0, 0xff],
            crate::controls::ColorFormat::Hex,
            true,
        );
        p.opacity(0.0, |p| {
            paint_bar_moving(
                p,
                &picker,
                view.dark,
                view.accent,
                None,
                &Motion::SETTLED,
                view.backdrop,
                None,
            );
        });
    });
    p.clip(nowhere, |p| {
        let settled = Motion::SETTLED;
        // The More tools menu too: it takes the mode menu's place while open.
        if let Some(mut more) = view.bar.menu_aside.clone() {
            more.open = true;
            let mut with_more = view.bar.clone();
            with_more.menu = more;
            paint_bar_moving(
                p,
                &with_more,
                view.dark,
                view.accent,
                None,
                &settled,
                view.backdrop,
                under,
            );
        }
    });
}

/// Lean warm-up for the key-opened colour picker (`can_return == false`): prepares only
/// the picker bar's open format menu (over the undimmed screen), the magnifier shadow, and
/// the shared tooltip/hint shadow, skipping Quick markup toolbars, lens, and Back-button bar
/// passes that a direct picker session can never display.
pub fn prepare_picker_overlay(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let mut bar = view.bar.clone();
    bar.menu.open = true;
    let clear = Under {
        image: frozen_part,
        origin: Point {
            x: view.monitor.left,
            y: view.monitor.top,
        },
        backdrop: view.backdrop,
        dim: 0.0,
        hole: &[],
    };
    let nowhere = RectF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    p.clip(nowhere, |p| {
        let settled = Motion::SETTLED;
        paint_bar_moving(
            p,
            &bar,
            view.dark,
            view.accent,
            None,
            &settled,
            view.backdrop,
            view.transparency.then_some(&clear),
        );
        crate::controls::prepare_magnifier(p, bar.scale_percent, view.dark, view.backdrop);
        crate::controls::prepare_hint(p, bar.scale_percent, view.dark, view.backdrop);
    });
}

/// Makes, before the first frame of the QR chips of `view` ([`MarkupView::chips`]), what
/// their fade in needs: their shadows and, with `view.transparency`, their blurred
/// backdrops, kept in `view.backdrop`, and the layer they fade in, made by painting each
/// once at its place fully transparent. Nothing shows. Call it with the painter of each
/// window they show on, once they are placed.
pub fn prepare_chips(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let Some(c) = view.markup.chips.filter(|c| !c.chips.is_empty()) else {
        return;
    };
    let hole = Shape::of(view.selection).hole();
    let under = Under {
        image: frozen_part,
        origin: Point {
            x: view.monitor.left,
            y: view.monitor.top,
        },
        backdrop: view.backdrop,
        dim: view.dim,
        hole: hole.points(),
    };
    let under = view.transparency.then_some(&under);
    let (dark, accent) = (view.dark, view.accent);
    for chip in c.chips {
        p.clip(RectF::from(chip_area(chip)), |p| {
            p.opacity(0.0, |p| {
                paint_chip_in(p, chip, None, dark, accent, view.backdrop, under, &[]);
            });
        });
    }
}

/// Makes, before the first frame of the toast of `view` ([`MarkupView::toast`]) and of
/// its notice ([`MarkupView::notice`]), what their frames need: the shadow and, with
/// `view.transparency`, the blurred backdrop where each rests, kept in `view.backdrop`, so
/// an entrance only moves and fades pictures already made. Paints nothing. Call it with
/// the painter of the window they show on.
pub fn prepare_toast(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let toasts: Vec<BarToast<'_>> = [view.markup.notice, view.markup.toast]
        .into_iter()
        .flatten()
        .map(|t| t.at_rest())
        .collect();
    if toasts.is_empty() {
        return;
    }
    let hole = Shape::of(view.selection).hole();
    let under = Under {
        image: frozen_part,
        origin: Point {
            x: view.monitor.left,
            y: view.monitor.top,
        },
        backdrop: view.backdrop,
        dim: view.dim,
        hole: hole.points(),
    };
    let under = view.transparency.then_some(&under);
    let nowhere = RectF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    p.clip(nowhere, |p| {
        for toast in &toasts {
            paint_bar_toast_in(p, toast, view.dark, view.backdrop, under);
        }
    });
}

/// Makes, before a tool flyout's first frame, what painting it needs (its shadow and, with
/// `view.transparency`, its blurred backdrop, kept in `view.backdrop`), so its opening
/// starts without a hitch. Paints nothing. Call it with the painter of
/// the window the flyout of `view` shows on.
pub fn prepare_flyout(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let Some(f) = view.markup.flyout else {
        return;
    };
    let hole = Shape::of(view.selection).hole();
    let under = Under {
        image: frozen_part,
        origin: Point {
            x: view.monitor.left,
            y: view.monitor.top,
        },
        backdrop: view.backdrop,
        dim: view.dim,
        hole: hole.points(),
    };
    let under = view.transparency.then_some(&under);
    let nowhere = RectF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    p.clip(nowhere, |p| {
        paint_flyout_in(
            p,
            f,
            view.dark,
            view.accent,
            None,
            &Motion::SETTLED,
            view.backdrop,
            under,
        );
    });
}

/// Space between a selection and its Quick markup toolbar, in DIPs. TODO(F7 observe): where
/// Snipping Tool's toolbar sits.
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
    // TODO(F7 observe): "Rectangle: size label while dragging": where it sits.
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
pub fn dim_alpha(dim: f32) -> u8 {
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
const BAR_REACH_DIP: f32 = 48.0;
/// When the parts that changed cover more than this share of the monitor, the whole frame
/// is painted instead, which costs less than many clipped passes.
const WHOLE_SHARE: f64 = 0.5;
/// At most this many parts are painted and presented on their own; more are merged.
const MAX_PARTS: usize = 8;
/// Two parts are joined into their bounding box when it adds at most this share of the
/// area they cover ([`merge`]).
const JOIN_WASTE: f64 = 0.25;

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
    /// A hash of Scan text's QR chips and their hover, and where each paints, shadow
    /// included.
    chips: Option<(u64, Vec<Rect>)>,
    /// A hash of chips that went and still fade out, and where they paint.
    chips_ghost: Option<(u64, Rect)>,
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
    /// A hash of the start-over hint and its opacity, and its area, shadow included.
    hint: Option<(u64, Rect)>,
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
    /// Whether the frame shows the start-over hint.
    pub fn shows_hint(&self) -> bool {
        self.hint.is_some()
    }

    /// Whether the frame shows the selection's outline pulse (at a strength above 0).
    pub fn shows_flash(&self) -> bool {
        self.flash.is_some()
    }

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
enum Mark {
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
const TAIL: usize = 16;

/// A freeform shape, told apart from another by its first point, its length, its bounds
/// and its last points: enough to find the new end of a shape being drawn.
#[derive(Debug, Clone, PartialEq)]
struct Stroke {
    /// Selected (closed), or being drawn.
    closed: bool,
    first: Point,
    count: usize,
    bounds: Rect,
    /// The last `min(count, TAIL)` points, oldest first; the rest are left at default.
    tail: [Point; TAIL],
}

impl Stroke {
    fn new(points: &[Point], bounds: Rect, closed: bool) -> Stroke {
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
struct TextPrint {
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
    grow_px(outer(placed), TEXT_LAYER_REACH_PX + 1).intersect(&t.clip)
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
                    .changed_with_hover(a.selected, b.selected, a.hovered, b.hovered)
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
    revision: u64,
    clip: Rect,
    dirty: Option<Vec<Rect>>,
    /// True when `doc` has no committed objects and no object is selected (e.g. starting the
    /// first stroke on a blank canvas), so `dirty` alone covers the entire non-transparent
    /// drawing when painting onto a blank virtual surface.
    only_in_progress: bool,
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
    pub fn clip_on_monitor(&self) -> Option<Rect> {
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
                (Some(a), Some(b)) => a.revision == b.revision && a.clip == b.clip,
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
    let slot_record_morph = m.record_morph.as_ref().map(|mo| outer(mo.panel()));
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
            .map_or(b.rect, |mo| outer(mo.panel(b)));
        pad_y(rect, bar_slide, bar_sliding)
    });
    let slot_menu = bar
        .filter(|b| b.menu_open())
        .map(|b| pad_y(b.menu.rect, bar_slide, bar_sliding));
    let slot_strip = view.strip.map(|strip| {
        let rect = m
            .toolbar_morph
            .as_ref()
            .map_or(strip.rect, |mo| outer(mo.panel(strip)));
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
        .map(|mo| outer(mo.panel(view.bar)));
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

fn grow_px(r: Rect, by: i32) -> Rect {
    Rect {
        left: r.left.saturating_sub(by),
        top: r.top.saturating_sub(by),
        right: r.right.saturating_add(by),
        bottom: r.bottom.saturating_add(by),
    }
}

/// The pixels `r` touches.
fn outer(r: RectF) -> Rect {
    Rect {
        left: r.left.floor() as i32,
        top: r.top.floor() as i32,
        right: r.right.ceil() as i32,
        bottom: r.bottom.ceil() as i32,
    }
}

/// Where a label (the size label, the Window-mode message) at `r` paints, shadow included.
fn label_area(r: RectF) -> Rect {
    grow_px(outer(r), LABEL_SHADOW_PX + 1)
}

/// Where the bars paint: each panel, the open menu, the flyout and the tooltip, with their
/// shadows.
fn bar_areas(view: &OverlayView<'_>) -> [Option<Rect>; BAR_AREAS] {
    let reach = dip_to_px(BAR_REACH_DIP, view.bar.scale_percent);
    let m = view.motion;
    let flyout = |f: &Flyout| grow_px(f.rect, dip_to_px(BAR_REACH_DIP, f.scale_percent));
    // A bar that is away paints nothing but its ghost.
    let bar = (!m.bar_away).then_some(view.bar);
    [
        bar.map(|b| {
            let rect = m
                .bar_morph
                .as_ref()
                .filter(|mo| mo.of(b))
                .map_or(b.rect, |mo| outer(mo.panel(b)));
            grow_px(rect, reach)
        }),
        bar.filter(|b| b.menu_open())
            .map(|b| grow_px(b.menu.rect, reach)),
        view.strip.map(|strip| {
            let strip_reach = dip_to_px(BAR_REACH_DIP, strip.scale_percent);
            let rect = m
                .toolbar_morph
                .as_ref()
                .map_or(strip.rect, |mo| outer(mo.panel(strip)));
            grow_px(rect, strip_reach)
        }),
        view.markup.flyout.map(flyout),
        view.markup.tooltip.map(|t| grow_px(t.rect, reach)),
        view.markup
            .key_tips
            .and_then(KeyTips::area)
            .map(|a| grow_px(a, reach)),
        // What went and still fades out: a menu, the bar replaced, the toolbar, a flyout.
        m.menu_ghost.as_ref().map(|(g, _)| grow_px(g.rect, reach)),
        m.bar_ghost.as_ref().map(|(g, _)| grow_px(g.rect, reach)),
        m.toolbar_ghost
            .as_ref()
            .map(|(g, _)| grow_px(g.rect, reach)),
        m.flyout_ghost.as_ref().map(|(f, _)| flyout(f)),
        m.tooltip_ghost
            .as_ref()
            .map(|(t, _)| grow_px(t.rect, reach)),
        m.key_tips_ghost
            .as_ref()
            .and_then(|(t, _)| t.area())
            .map(|a| grow_px(a, reach)),
        // The capture bar's morph when `bar_away` is true (otherwise tracked in slot 0).
        m.bar_morph
            .as_ref()
            .filter(|mo| bar.is_none() || !mo.of(view.bar))
            .map(|morph| grow_px(outer(morph.panel(view.bar)), reach)),
        // Combined capture mode's or standard mode's standing toolbar morphing into the record bar.
        m.record_morph.as_ref().map(|morph| {
            let morph_reach = dip_to_px(BAR_REACH_DIP, morph.to.scale_percent);
            grow_px(outer(morph.panel()), morph_reach)
        }),
        // Standing toolbar morphing when `view.strip` is absent (otherwise tracked in slot 2).
        m.toolbar_morph
            .as_ref()
            .filter(|_| view.strip.is_none())
            .map(|morph| grow_px(morph.from.rect, reach)),
        view.markup.pinned_format.map(flyout),
    ]
}

/// Where the colour picker's bar stands on `monitor`.
fn picker_rect(monitor: &Monitor) -> Rect {
    crate::controls::color_picker_bar(
        monitor,
        [0, 0, 0, 0xff],
        crate::controls::ColorFormat::Hex,
        true,
    )
    .rect
}

/// How many areas [`bar_areas`] tells.
const BAR_AREAS: usize = 16;

/// Where a QR chip paints, shadow included.
fn chip_area(c: &Chip) -> Rect {
    grow_px(c.rect, dip_to_px(BAR_REACH_DIP, c.scale_percent))
}

/// Where the outline round a hovered chip's `code` paints at `scale`, a pixel to spare.
fn outline_area(code: Rect, scale: u32) -> Rect {
    grow_px(code, dip_to_px(CODE_OUTLINE_DIP, scale).max(1) + 1)
}

/// Where the start-over or zones breadcrumb hint paints, shadow included.
fn hint_area(view: &OverlayView<'_>) -> Option<Rect> {
    let reach = crate::controls::hint_shadow_reach_px(view.bar.scale_percent);
    view.markup.hint.map(|t| grow_px(t.rect, reach))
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
    let entrance = |e: &crate::controls::Entrance| (e.opacity.to_bits(), e.slide.to_bits());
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
        let morph_reach = dip_to_px(BAR_REACH_DIP, morph.to.scale_percent);
        (h.finish(), grow_px(outer(morph.panel()), morph_reach))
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
        let rect = morph.map_or(b.rect, |mo| outer(mo.panel(b)));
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
            .map_or(strip.rect, |mo| outer(mo.panel(strip)));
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
        .map(|morph| {
            let mut h = DefaultHasher::new();
            (morph.from.rect, morph.t.to_bits(), morph.fade.to_bits()).hash(&mut h);
            (h.finish(), grow_px(outer(morph.panel(view.bar)), reach))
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
    let entrance = |e: &crate::controls::Entrance| (e.opacity.to_bits(), e.slide.to_bits());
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
    m.chips_fade.map(f32::to_bits).hash(h);
    m.chips_ghost
        .as_ref()
        .map(|(c, o)| (&**c, o.to_bits()))
        .hash(h);
}

/// The copy buttons' cross-fades of `motion` into `h`: the bar's and the chips'.
fn copy_fades_hash(motion: &Motion, h: &mut DefaultHasher) {
    for f in &motion.copy_fades {
        (f.id, f.copy.to_bits(), f.check.to_bits()).hash(h);
    }
}

/// How far the selection's marks and outer cutout lift shadow reach outward from its edge,
/// in pixels at `scale`.
fn marks_reach(scale: u32) -> i32 {
    dip_to_px(MARKS_REACH_DIP.max(CUTOUT_SHADOW_REACH_DIP), scale).max(1) + 2
}

/// How far the selection's marks reach inward from its edge, in pixels at `scale`
/// (the cutout lift shadow paints only outside the selection).
fn marks_inner_reach(scale: u32) -> i32 {
    dip_to_px(MARKS_REACH_DIP, scale).max(1) + 2
}

/// What `view` shows, for [`changed_parts`].
pub fn footprint(view: &OverlayView<'_>) -> Footprint {
    let scale = view.bar.scale_percent;
    let moving = if view.markup.extractor.is_some() {
        SelectionMotion::SETTLED
    } else {
        view.motion.marks
    };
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
    let drawing = view
        .markup
        .drawing
        .filter(|d| {
            marks_owns_markup
                && !view.exiting
                && (d.doc.objects().next().is_some()
                    || d.in_progress.is_some()
                    || d.caption_frame.is_some())
        })
        .and_then(|d| {
            Some(DrawingPrint {
                revision: d.revision,
                clip: drawing_clip(&shape)?,
                dirty: d.dirty.map(<[Rect]>::to_vec),
                only_in_progress: d.doc.objects().next().is_none() && d.selected.is_none(),
            })
        });
    let m = &view.motion;
    let text = view
        .markup
        .text
        .filter(|_| marks_owns_markup && !view.exiting)
        .and_then(|t| {
            Some(TextPrint {
                revision: t.revision,
                clip: drawing_clip(&shape)?,
                origin: t.origin,
                selected: t.selected,
                hovered: t.hovered,
                lines: SameLines(Arc::clone(t.lines)),
                opacity: m.words_fade.unwrap_or(1.0).to_bits(),
            })
        });
    let text_ghost = m
        .words_ghost
        .as_ref()
        .filter(|_| marks_owns_markup && !view.exiting)
        .and_then(|(g, opacity)| {
            Some(TextPrint {
                revision: 0,
                clip: drawing_clip(&shape)?,
                origin: g.origin,
                selected: g.selected,
                hovered: g.hovered,
                lines: SameLines(Arc::clone(&g.lines)),
                opacity: opacity.to_bits(),
            })
        });
    let chips = view
        .markup
        .chips
        .filter(|c| !view.exiting && !c.chips.is_empty())
        .map(|c| {
            let mut h = DefaultHasher::new();
            (c.chips, c.hovered).hash(&mut h);
            copy_fades_hash(m, &mut h);
            m.chips_fade.map(f32::to_bits).hash(&mut h);
            (h.finish(), c.chips.iter().map(chip_area).collect())
        });
    let chips_ghost = m.chips_ghost.as_ref().and_then(|(c, opacity)| {
        let area = c.iter().map(chip_area).reduce(|a, b| a.union(&b))?;
        let mut h = DefaultHasher::new();
        (&**c, opacity.to_bits()).hash(&mut h);
        copy_fades_hash(m, &mut h);
        Some((h.finish(), area))
    });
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
            (h.finish(), outer(g.rect()))
        }),
        drawing,
        text,
        text_ghost,
        chips,
        chips_ghost,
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
        hint: view.markup.hint.and_then(|t| {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            view.motion.hint_fade.map(f32::to_bits).hash(&mut h);
            Some((h.finish(), hint_area(view)?))
        }),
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

/// What to paint for a frame that shows `now` over a target that shows `before`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    /// The whole frame: there is no earlier frame, something every pixel depends on
    /// changed, or the parts would cover most of it.
    Whole,
    /// Only these parts, virtual-desktop pixels inside the monitor; they may overlap
    /// (each is painted whole, so overlaps come out the same). None at all when nothing
    /// changed.
    Parts(Vec<Rect>),
}

/// Which parts of the monitor differ between a frame showing `before` (`None`: unknown, as
/// before the first frame) and one showing `now`. Every pixel outside the parts is the same
/// in both frames.
pub fn changed_parts(before: Option<&Footprint>, now: &Footprint) -> Changed {
    let Some(before) = before else {
        return Changed::Whole;
    };
    if before.whole != now.whole {
        return Changed::Whole;
    }
    let reach = marks_reach(now.whole.scale);
    let inner_reach = marks_inner_reach(now.whole.scale);
    let mut parts = Vec::new();
    if before.dim != now.dim {
        if now.whole.painted_dim {
            return Changed::Whole;
        }
        // DComp handles the dim bands when `painted_dim == false`; only pixels on the
        // marks layer that depend on `dim` need repainting.
        if now.whole.transparency {
            for (i, slot) in before.bars.slots.iter().enumerate() {
                if BAR_SLOT_ACRYLIC[i]
                    && let Some((_, r)) = slot
                {
                    parts.push(*r);
                }
            }
            for (i, slot) in now.bars.slots.iter().enumerate() {
                if BAR_SLOT_ACRYLIC[i]
                    && let Some((_, r)) = slot
                {
                    parts.push(*r);
                }
            }
            for (_, rs) in before.chips.iter().chain(&now.chips) {
                parts.extend(rs.iter().copied());
            }
            parts.extend(
                before
                    .chips_ghost
                    .iter()
                    .chain(&now.chips_ghost)
                    .chain(&before.toast)
                    .chain(&now.toast)
                    .chain(&before.notice)
                    .chain(&now.notice)
                    .chain(&before.hint)
                    .chain(&now.hint)
                    .map(|(_, r)| *r),
            );
        }
        // Cutout lift shadow for `Mark::Rect` is owned by the compositor's selection line,
        // so `dim` changes no longer dirty the rectangle's shadow ring on the marks layer.
        if before.extractor.as_ref().is_some_and(|e| e.lines.is_some())
            || now.extractor.as_ref().is_some_and(|e| e.lines.is_some())
        {
            for mark in [&before.mark, &now.mark] {
                if let Mark::Rect(rect) = mark {
                    parts.push(grow_px(*rect, reach));
                }
            }
        }
    }
    if before.mark != now.mark || before.marks_look != now.marks_look {
        let acrylic: &[Option<Rect>] = if now.whole.transparency {
            &now.bars.acrylic
        } else {
            &[]
        };
        mark_parts_bands(
            &before.mark,
            &now.mark,
            reach,
            inner_reach,
            acrylic,
            &mut parts,
        );
    }
    if let (Some(a), Some(b)) = (&before.fallback, &now.fallback) {
        fallback_parts(
            **a,
            **b,
            before.marks_look != now.marks_look,
            reach,
            inner_reach,
            &mut parts,
        );
    }
    if before.ghost != now.ghost {
        for (_, r) in before.ghost.iter().chain(&now.ghost) {
            let (buf, n) = ring(*r, inner_reach);
            parts.extend_from_slice(&buf[..n]);
        }
    }
    drawing_parts(before.drawing.as_ref(), now.drawing.as_ref(), &mut parts);
    text_parts(before.text.as_ref(), now.text.as_ref(), &mut parts);
    text_parts(
        before.text_ghost.as_ref(),
        now.text_ghost.as_ref(),
        &mut parts,
    );
    if before.chips_ghost != now.chips_ghost {
        parts.extend(
            before
                .chips_ghost
                .iter()
                .chain(&now.chips_ghost)
                .map(|(_, r)| *r),
        );
    }
    if before.chips != now.chips {
        parts.extend(
            before
                .chips
                .iter()
                .chain(&now.chips)
                .flat_map(|(_, r)| r.iter().copied()),
        );
    }
    if before.outline != now.outline {
        parts.extend(before.outline.iter().chain(&now.outline));
    }
    if before.label != now.label {
        parts.extend(before.label.iter().chain(&now.label).map(|(_, r)| *r));
    }
    if before.bar_value != now.bar_value {
        parts.extend(
            before
                .bar_value
                .iter()
                .chain(&now.bar_value)
                .map(|(_, r)| *r),
        );
    }
    if before.magnifier != now.magnifier {
        parts.extend(
            before
                .magnifier
                .iter()
                .chain(&now.magnifier)
                .map(|(_, r)| *r),
        );
    }
    if before.lens != now.lens {
        parts.extend(before.lens.iter().chain(&now.lens).map(|(_, r)| *r));
    }
    if before.flash != now.flash
        || ((before.flash.is_some() || now.flash.is_some()) && before.mark != now.mark)
    {
        // The pulse glows just outside the selection's edge: a ring round a rectangle.
        let glow = glow_reach(now.whole.scale);
        for mark in [&before.mark, &now.mark] {
            match mark {
                Mark::None => {}
                Mark::Rect(rect) | Mark::Light(rect) => {
                    parts.extend(ring_outside(*rect, glow));
                }
                Mark::Points(stroke) => parts.push(grow_px(stroke.bounds, glow)),
            }
        }
    }
    if before.exiting_marks_fade != now.exiting_marks_fade {
        for mark in [&before.mark, &now.mark] {
            if let Mark::Rect(rect) = mark {
                let (buf, n) = ring_bands(*rect, reach, inner_reach);
                parts.extend_from_slice(&buf[..n]);
            }
        }
    }
    if before.hint != now.hint {
        parts.extend(before.hint.iter().chain(&now.hint).map(|(_, r)| *r));
    }
    if before.extractor != now.extractor
        || ((before.extractor.is_some() || now.extractor.is_some()) && before.mark != now.mark)
    {
        extractor_parts(
            (before.extractor.as_ref(), &before.mark),
            (now.extractor.as_ref(), &now.mark),
            now.whole.scale,
            &mut parts,
        );
    }
    if before.scan_glow != now.scan_glow
        || ((before.scan_glow.is_some() || now.scan_glow.is_some()) && before.mark != now.mark)
    {
        let glow = glow_reach_px(now.whole.scale);
        for m in [&before.mark, &now.mark] {
            if let Mark::Rect(rect) = m {
                parts.extend(ring_outside(*rect, glow));
            }
        }
    }
    if before.toast != now.toast {
        parts.extend(before.toast.iter().chain(&now.toast).map(|(_, r)| *r));
    }
    if before.notice != now.notice {
        parts.extend(before.notice.iter().chain(&now.notice).map(|(_, r)| *r));
    }
    if before.snap_guides != now.snap_guides
        || ((before.snap_guides.is_some() || now.snap_guides.is_some())
            && (before.mark != now.mark || before.marks_look != now.marks_look))
    {
        parts.extend(
            before
                .snap_guides
                .iter()
                .chain(&now.snap_guides)
                .map(|(_, _, r)| *r),
        );
    }
    for (a, b) in before.bars.slots.iter().zip(&now.bars.slots) {
        if a != b {
            parts.extend(a.iter().chain(b).map(|(_, r)| *r));
        }
    }
    let monitor = now.whole.monitor;
    let mut write = 0;
    for read in 0..parts.len() {
        if let Some(clipped) = parts[read].intersect(&monitor) {
            parts[write] = clipped;
            write += 1;
        }
    }
    parts.truncate(write);
    let parts = merge(parts);
    let covered: u64 = parts.iter().map(area).sum();
    if covered as f64 > WHOLE_SHARE * area(&monitor) as f64 {
        return Changed::Whole;
    }
    Changed::Parts(parts)
}

/// Adds the parts where the Text extractor's part changed from `a` to `b`, each with the
/// selection's mark it went with: the ring the glow paints and its inside where the lines
/// dim it (the selection's outline and handles are owned by the compositor's selection line).
fn extractor_parts(
    a: (Option<&ExtractorPrint>, &Mark),
    b: (Option<&ExtractorPrint>, &Mark),
    scale: u32,
    parts: &mut Vec<Rect>,
) {
    let rects = [a.1, b.1].map(|m| match m {
        Mark::Rect(rect) | Mark::Light(rect) => Some(*rect),
        Mark::None | Mark::Points(_) => None,
    });
    let rects = rects.iter().flatten();
    let (ea, eb) = (a.0, b.0);
    if ea.map(|e| e.glow) != eb.map(|e| e.glow)
        || (a.1 != b.1 && (ea.and_then(|e| e.glow).is_some() || eb.and_then(|e| e.glow).is_some()))
    {
        let glow = glow_reach_px(scale);
        parts.extend(rects.clone().flat_map(|r| ring_outside(*r, glow)));
    }
    let lines_changed = ea.map(|e| (e.lines, e.marks && e.lines.is_some()))
        != eb.map(|e| (e.lines, e.marks && e.lines.is_some()));
    if lines_changed
        || (a.1 != b.1
            && (ea.and_then(|e| e.lines).is_some() || eb.and_then(|e| e.lines).is_some()))
    {
        let reach = marks_reach(scale);
        parts.extend(rects.map(|r| grow_px(*r, reach)));
    }
}

fn area(r: &Rect) -> u64 {
    u64::from(r.width()) * u64::from(r.height())
}

/// What `view` shows on the compositor underlay layer (`Layers::underlay`), for
/// [`underlay_changed_parts`].
pub fn underlay_footprint(view: &OverlayView<'_>) -> UnderlayFootprint {
    let owns = !view.exiting && underlay_owns_markup(view.markup.extractor.as_ref());
    let clip = owns
        .then(|| drawing_clip(&Shape::of(view.selection)))
        .flatten();
    let drawing = clip.and_then(|clip| {
        let d = view.markup.drawing.filter(|d| {
            d.doc.objects().next().is_some() || d.in_progress.is_some() || d.caption_frame.is_some()
        })?;
        Some(DrawingPrint {
            revision: d.revision,
            clip,
            dirty: d.dirty.map(<[Rect]>::to_vec),
            only_in_progress: d.doc.objects().next().is_none() && d.selected.is_none(),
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

/// Which parts of the monitor differ on the underlay layer between `before` and `now`, for
/// off-screen targets without a hardware visual clip ([`paint_underlay_parts`]).
pub fn underlay_changed_parts(
    before: Option<&UnderlayFootprint>,
    now: &UnderlayFootprint,
) -> Changed {
    let Some(before) = before else {
        return Changed::Whole;
    };
    if before.monitor != now.monitor || before.accent != now.accent || before.exiting != now.exiting
    {
        return Changed::Whole;
    }
    let mut parts = Vec::new();
    drawing_parts(before.drawing.as_ref(), now.drawing.as_ref(), &mut parts);
    text_parts(before.text.as_ref(), now.text.as_ref(), &mut parts);
    text_parts(
        before.text_ghost.as_ref(),
        now.text_ghost.as_ref(),
        &mut parts,
    );
    let monitor = now.monitor;
    parts.retain_mut(|r| {
        if let Some(c) = r.intersect(&monitor) {
            *r = c;
            true
        } else {
            false
        }
    });
    let parts = merge(parts);
    let covered: u64 = parts.iter().map(area).sum();
    if covered as f64 > WHOLE_SHARE * area(&monitor) as f64 {
        return Changed::Whole;
    }
    Changed::Parts(parts)
}

/// Dirty rectangles (virtual-desktop pixels, intersected with `now.clip_on_monitor()`) that
/// [`UnderlayLayer`] must repaint into its virtual surface, knowing DirectComposition clips
/// the visual to `now.clip_on_monitor()` atomically in hardware.
///
/// Shrinking the selection clip returns an empty `Vec` (zero pixels painted; only the visual
/// clip updates in the same commit as `dim_bands` and `SelectionLine`). Growing or moving
/// repaints only the newly exposed strips inside `now.clip_on_monitor()`.
pub(crate) fn underlay_surface_parts(
    before: Option<&UnderlayFootprint>,
    now: &UnderlayFootprint,
    initial_drawing_bounds: Option<Rect>,
) -> Vec<Rect> {
    let Some(clip_on_mon) = now.clip_on_monitor() else {
        return Vec::new();
    };
    let Some(before) = before else {
        return vec![clip_on_mon];
    };
    if before.monitor != now.monitor || before.accent != now.accent || before.exiting != now.exiting
    {
        return vec![clip_on_mon];
    }
    let mut parts = Vec::new();
    match (before.drawing.as_ref(), now.drawing.as_ref()) {
        (None, None) => {}
        (Some(a), Some(b)) => {
            if a.clip != b.clip {
                let (buf, n) = rect_change_bands(a.clip, b.clip, 0, 0);
                for r in &buf[..n] {
                    if let Some(exposed) = r.intersect(&b.clip) {
                        parts.push(exposed);
                    }
                }
            }
            if a.revision != b.revision {
                match &b.dirty {
                    Some(dirty) => parts.extend(
                        dirty
                            .iter()
                            .filter_map(|d| d.intersect(&b.clip))
                            .map(|r| grow_px(r, 1)),
                    ),
                    None => parts.push(b.clip),
                }
            }
        }
        (None, Some(b)) => {
            if b.only_in_progress
                && let Some(dirty) = &b.dirty
            {
                parts.extend(
                    dirty
                        .iter()
                        .filter_map(|d| d.intersect(&b.clip))
                        .map(|r| grow_px(r, 1)),
                );
            } else if let Some(bounds) = initial_drawing_bounds {
                if let Some(r) = grow_px(bounds, 2).intersect(&b.clip) {
                    parts.push(r);
                }
            } else {
                parts.push(b.clip);
            }
        }
        (Some(a), None) => {
            if let Some(r) = a.clip.intersect(&clip_on_mon) {
                parts.push(r);
            }
        }
    }
    for (a, b) in [
        (before.text.as_ref(), now.text.as_ref()),
        (before.text_ghost.as_ref(), now.text_ghost.as_ref()),
    ] {
        match (a, b) {
            (Some(a), Some(b))
                if a.clip != b.clip
                    && a.origin == b.origin
                    && a.lines == b.lines
                    && a.selected == b.selected
                    && a.hovered == b.hovered
                    && a.opacity == b.opacity =>
            {
                let (buf, n) = rect_change_bands(a.clip, b.clip, 0, 0);
                for r in &buf[..n] {
                    if let Some(exposed) = r.intersect(&b.clip) {
                        if let Some(wa) = words_area(b) {
                            if let Some(hit) = exposed.intersect(&wa) {
                                parts.push(hit);
                            }
                        } else {
                            parts.push(exposed);
                        }
                    }
                }
            }
            _ => text_parts(a, b, &mut parts),
        }
    }
    parts.retain_mut(|r| {
        if let Some(c) = r.intersect(&clip_on_mon) {
            *r = c;
            true
        } else {
            false
        }
    });
    merge(parts)
}

/// Bounding box of all drawn objects in `d` (virtual-desktop pixels), or `None` when a
/// selected object's transform frame extends beyond object bounds.
pub(crate) fn drawing_content_bounds(d: &DrawingView<'_>) -> Option<Rect> {
    if d.selected.is_some() {
        return None;
    }
    // A draft includes its grips even with animation disabled. During
    // fade-out only the empty frame survives the caption commit.
    let mut bounds = match d.in_progress {
        Some(snip_draw::Object::Text(t)) => Some(outer(t.edit_bounds())),
        _ => d.caption_frame.map(|(frame, _)| outer(frame.edit_bounds())),
    };
    let mut add = |o: &snip_draw::Object| {
        let r = outer(snip_draw::bounds(o));
        bounds = Some(bounds.map_or(r, |a| a.union(&r)));
    };
    for (id, o) in d.doc.objects() {
        if d.hidden != Some(id) {
            add(o);
        }
    }
    if let Some(o) = d.in_progress {
        add(o);
    }
    bounds
}

/// Adds the parts where the drawing changed from `a` to `b`: where it changed inside the
/// clip (`dirty`, or the whole clip when unknown), and, when the clip moved, between the
/// two clips. A drawing that appears or goes repaints its clip.
fn drawing_parts(a: Option<&DrawingPrint>, b: Option<&DrawingPrint>, parts: &mut Vec<Rect>) {
    match (a, b) {
        (None, None) => {}
        (Some(a), Some(b)) => {
            if a.clip != b.clip {
                rect_change(a.clip, b.clip, 1, parts);
            }
            if a.revision != b.revision {
                match &b.dirty {
                    Some(dirty) => parts.extend(
                        dirty
                            .iter()
                            .filter_map(|d| d.intersect(&b.clip))
                            .map(|r| grow_px(r, 1)),
                    ),
                    None => parts.push(grow_px(b.clip, 1)),
                }
            }
        }
        (Some(d), None) | (None, Some(d)) => parts.push(grow_px(d.clip, 1)),
    }
}

/// Adds the parts of the marks layer that changed between two `selection_on_marks` fallback
/// states: the painted dim hole, the fading light cover, and the rectangle frame (its geometry,
/// handle visibility, and animated `marks_look`).
fn fallback_parts(
    a: FallbackPaint,
    b: FallbackPaint,
    look_changed: bool,
    out_reach: i32,
    inner_reach: i32,
    parts: &mut Vec<Rect>,
) {
    if a.dim_hole != b.dim_hole {
        match (a.dim_hole, b.dim_hole) {
            (Some(ra), Some(rb)) => {
                let (buf, n) = rect_change_bands(ra, rb, 0, 0);
                parts.extend_from_slice(&buf[..n]);
            }
            (Some(r), None) | (None, Some(r)) => parts.push(r),
            (None, None) => {}
        }
    }
    if a.light_cover != b.light_cover {
        match (a.light_cover, b.light_cover) {
            (Some((ra, _)), Some((rb, _))) if ra == rb => parts.push(ra),
            (Some((ra, _)), Some((rb, _))) => {
                parts.push(ra);
                parts.push(rb);
            }
            (Some((r, _)), None) | (None, Some((r, _))) => parts.push(r),
            (None, None) => {}
        }
    }
    if a.frame != b.frame || (look_changed && (a.frame.is_some() || b.frame.is_some())) {
        match (a.frame, b.frame) {
            (Some((ra, _)), Some((rb, _))) if ra == rb => {
                let (buf, n) = ring_bands(ra, out_reach, inner_reach);
                parts.extend_from_slice(&buf[..n]);
            }
            (Some((ra, _)), Some((rb, _))) => {
                let (buf, n) = rect_change_bands(ra, rb, out_reach, inner_reach);
                parts.extend_from_slice(&buf[..n]);
            }
            (Some((r, _)), None) | (None, Some((r, _))) => {
                let (buf, n) = ring_bands(r, out_reach, inner_reach);
                parts.extend_from_slice(&buf[..n]);
            }
            (None, None) => {}
        }
    }
}

/// Adds the parts of the marks layer where a change of the selection from `a` to `b` can
/// change pixels: a freeform shape's marks and painted dim within its bounds; and, under
/// the bars (`bars`: where they paint), wherever the hole changed, as their acrylic shows
/// the picture dimmed around it. Rectangular selection outlines, shadows and handles are
/// owned by the compositor's selection line (`SelectionLine`), and zone lines by `ZoneLine`,
/// so neither dirties rings on the marks layer.
fn mark_parts_bands(
    a: &Mark,
    b: &Mark,
    out_reach: i32,
    inner_reach: i32,
    bars: &[Option<Rect>],
    parts: &mut Vec<Rect>,
) {
    match (a, b) {
        (Mark::Points(sa), Mark::Points(sb)) if grew(sa, sb).is_some() => {
            // A freeform shape being drawn grew: only its new end changed, from the last
            // segment it had (whose end becomes a join). No cutout shadow while drawing.
            if let Some(r) = grew(sa, sb).and_then(bounds) {
                parts.push(grow_px(r, inner_reach));
            }
        }
        _ => {
            for mark in [a, b] {
                if let Mark::Points(stroke) = mark {
                    let pad = if stroke.closed {
                        out_reach
                    } else {
                        inner_reach
                    };
                    parts.push(grow_px(stroke.bounds, pad));
                }
            }
        }
    }
    let (ha, hb) = (mark_hole(a), mark_hole(b));
    if ha == hb {
        return;
    }
    // A rectangular hole clips acrylic dimmed vs plain on exact integer pixel edges
    // (`around(shape, hole)` with aliased clip), so only pixels in `(ha \ hb) U (hb \ ha)`
    // change; expanding by `out_reach`/`inner_reach` falsely dirties bars beside or inside
    // nested zones. Freeform `Mark::Points` already pushed its grown bounds above.
    let (changed_buf, changed_n) = match (ha, hb) {
        (Some(ra), Some(rb)) => rect_change_bands(ra, rb, 0, 0),
        (Some(r), None) | (None, Some(r)) => {
            ([r, Rect::default(), Rect::default(), Rect::default()], 1)
        }
        (None, None) => ([Rect::default(); 4], 0),
    };
    for c in &changed_buf[..changed_n] {
        parts.extend(bars.iter().flatten().filter_map(|bar| c.intersect(bar)));
    }
}

#[cfg(test)]
fn mark_parts(a: &Mark, b: &Mark, reach: i32, bars: &[Option<Rect>], parts: &mut Vec<Rect>) {
    mark_parts_bands(a, b, reach, reach, bars, parts);
}

/// The undimmed hole of `mark`, as far as the bars' acrylic can tell: a rectangle's, or a
/// selected freeform shape's bounds (inside which its hole lies). `None` without one.
fn mark_hole(mark: &Mark) -> Option<Rect> {
    match mark {
        Mark::Rect(rect) | Mark::Light(rect) => Some(*rect),
        Mark::Points(stroke) if stroke.closed => Some(stroke.bounds),
        Mark::None | Mark::Points(_) => None,
    }
}

/// The pixels within `reach` of the edge of `r`, either way: four thin bands, or `r` grown
/// by `reach` when it is too small to have an inside past that.
/// The band `reach` wide just outside `r`: four rectangles round it.
fn ring_outside(r: Rect, reach: i32) -> [Rect; 4] {
    let o = grow_px(r, reach);
    [
        Rect { bottom: r.top, ..o },
        Rect { top: r.bottom, ..o },
        Rect {
            left: o.left,
            top: r.top,
            right: r.left,
            bottom: r.bottom,
        },
        Rect {
            left: r.right,
            top: r.top,
            right: o.right,
            bottom: r.bottom,
        },
    ]
}

fn ring(r: Rect, reach: i32) -> ([Rect; 4], usize) {
    ring_bands(r, reach, reach)
}

fn ring_bands(r: Rect, out_reach: i32, inner_reach: i32) -> ([Rect; 4], usize) {
    let o = grow_px(r, out_reach);
    let i = grow_px(r, -inner_reach);
    if i.is_empty() {
        return ([o, Rect::default(), Rect::default(), Rect::default()], 1);
    }
    (
        [
            Rect { bottom: i.top, ..o },
            Rect { top: i.bottom, ..o },
            Rect {
                left: o.left,
                top: i.top,
                right: i.left,
                bottom: i.bottom,
            },
            Rect {
                left: i.right,
                top: i.top,
                right: o.right,
                bottom: i.bottom,
            },
        ],
        4,
    )
}

/// When the open shape `b` is `a` with points added: those points with the last two of
/// `a` (its last segment, whose end becomes a join), what changed. `None` when `b` is not
/// `a` grown, or the change reaches past what `b` keeps of its end.
fn grew<'b>(a: &Stroke, b: &'b Stroke) -> Option<&'b [Point]> {
    if a.closed || b.closed || a.first != b.first || b.count < a.count || a.count == 0 {
        return None;
    }
    // The same shape: the last point of `a` is where `b` has it.
    if b.at(a.count - 1)? != a.at(a.count - 1)? {
        return None;
    }
    b.since(a.count.saturating_sub(2))
}

/// Adds the parts where a rectangular selection changing from `a` to `b` changes pixels:
/// the frame between both together grown by `reach` and their common part shrunk by it
/// (four bands at most), or each grown by `reach` when they share nothing past their marks.
fn rect_change(a: Rect, b: Rect, reach: i32, parts: &mut Vec<Rect>) {
    let (buf, n) = rect_change_bands(a, b, reach, reach);
    parts.extend_from_slice(&buf[..n]);
}

/// Stack-backed implementation of [`rect_change`], expanding outward by `out_reach` and
/// shrinking the common interior by `inner_reach`, returning up to four non-empty bands.
fn rect_change_bands(a: Rect, b: Rect, out_reach: i32, inner_reach: i32) -> ([Rect; 4], usize) {
    let inner = a
        .intersect(&b)
        .map(|r| grow_px(r, -inner_reach))
        .filter(|r| !r.is_empty());
    let Some(inner) = inner else {
        return (
            [
                grow_px(a, out_reach),
                grow_px(b, out_reach),
                Rect::default(),
                Rect::default(),
            ],
            2,
        );
    };
    let o = grow_px(a.union(&b), out_reach);
    let bands = [
        Rect {
            bottom: inner.top,
            ..o
        },
        Rect {
            top: inner.bottom,
            ..o
        },
        Rect {
            left: o.left,
            top: inner.top,
            right: inner.left,
            bottom: inner.bottom,
        },
        Rect {
            left: inner.right,
            top: inner.top,
            right: o.right,
            bottom: inner.bottom,
        },
    ];
    let mut out = [Rect::default(); 4];
    let mut n = 0;
    for r in bands {
        if !r.is_empty() {
            out[n] = r;
            n += 1;
        }
    }
    (out, n)
}

/// `parts` with two joined into their bounding box only when it adds little: at most
/// [`JOIN_WASTE`] of what the two cover. Parts that overlap but would make a much bigger
/// box (a size label inside the selection's corner touches the bands of two edges) stay
/// apart, overlapping: joining them would chain the thin bands along the selection's edges
/// into its whole bounding box. Past [`MAX_PARTS`], the pair whose join adds the least is
/// joined anyway.
fn merge(mut parts: Vec<Rect>) -> Vec<Rect> {
    parts.retain(|r| !r.is_empty());
    loop {
        let n = parts.len();
        // (first, second, area the join adds, area the two cover)
        let mut best: Option<(usize, usize, u64, u64)> = None;
        for i in 0..n {
            for j in i + 1..n {
                let (a, b) = (parts[i], parts[j]);
                let shared = a.intersect(&b).map_or(0, |r| area(&r));
                let covered = (area(&a) + area(&b)).saturating_sub(shared);
                let added = area(&a.union(&b)).saturating_sub(covered);
                if best.is_none_or(|(_, _, least, _)| added < least) {
                    best = Some((i, j, added, covered));
                }
            }
        }
        match best {
            Some((i, j, added, covered))
                if added as f64 <= JOIN_WASTE * covered as f64 || n > MAX_PARTS =>
            {
                let b = parts.swap_remove(j);
                parts[i] = parts[i].union(&b);
            }
            _ => return parts,
        }
    }
}

/// Paints the capture bar with its menu open, as acrylic, off-screen at `scale_percent` in
/// the `dark` or light theme, so the overlay's first frame on a monitor of that scale does
/// not wait for Direct2D to prepare the effects behind acrylic (measured at 7 to 15 ms the
/// first time, once per blur size), nor its first opening for the bars' shadows
/// ([`prepare_overlay`]): `backdrop` (the monitor's window's) keeps them (2026-11-29: about
/// 2 ms of the first opening). Call it whenever the overlay's windows are made, once per
/// window.
pub fn warm_up(
    renderer: &Renderer,
    scale_percent: u32,
    dark: bool,
    backdrop: &Backdrop,
) -> Result<(), WinError> {
    let px = |dip: f32| dip_to_px(dip, scale_percent).max(1);
    // Room for the bar and its open menu.
    let size = Size {
        w: px(320.0).unsigned_abs(),
        h: px(260.0).unsigned_abs(),
    };
    let bounds = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(size.w).unwrap_or(i32::MAX),
        bottom: i32::try_from(size.h).unwrap_or(i32::MAX),
    };
    let monitor = Monitor {
        id: MonitorId(0),
        bounds,
        scale_percent,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()])
        .map_err(|_| WinError::new("render: warm-up layout", E_INVALIDARG))?;
    let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 0);
    let mut bar = capture_bar(&monitor, Mode::Rectangle, false, false, false, false);
    bar.menu.open = true;
    let mut picture = Bitmap::new(size);
    picture.bgra.fill(0x80);
    let image = renderer.image(&picture)?;
    let mut target = renderer.offscreen(size)?;
    let view = OverlayView {
        selection: &selection,
        bar: &bar,
        strip: None,
        focus: None,
        monitor: bounds,
        dim: 0.25,
        size_label: None,
        dark,
        accent: [0, 0, 0, 0xff],
        motion: &Motion::SETTLED,
        backdrop,
        transparency: true,
        exiting: false,
        markup: MarkupView::default(),
    };
    let mut p = target.begin()?;
    paint_overlay(&mut p, &image, &view);
    prepare_overlay(&mut p, &image, &view);
    // Blur and pixelate at the starting strength, so the first blur drawn does not wait
    // for Direct2D to prepare their effects either.
    let mut doc = Document::new(size);
    let half = (size.w / 2) as f32;
    for (i, look) in [BlurLook::Blur, BlurLook::Pixelate].into_iter().enumerate() {
        let left = i as f32 * half;
        doc.add(Object::Blur(Blur {
            rect: RectF {
                left,
                top: 0.0,
                right: left + half,
                bottom: size.h as f32,
            },
            look,
            strength: default_style().blur.strength_of(look),
        }));
    }
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    paint_document(
        &mut p,
        Some(&backing),
        &doc,
        None,
        None,
        ViewTransform::IDENTITY,
    );
    let done = p.finish();
    // The blurred backdrops of the grey picture are of no use; the shadows stay.
    backdrop.clear();
    done
}

/// Warms the capture bar on the hidden marks layer after an idle trim. Uses its
/// own drawing context and back buffer, without presenting. The next show must
/// repaint the marks in full before presenting, just as after any other hide.
pub fn warm_marks(
    renderer: &Renderer,
    target: &mut crate::Target,
    bar: &Bar,
    dark: bool,
    accent: [u8; 4],
    transparency: bool,
    backdrop: &Backdrop,
) -> Result<(), WinError> {
    // Only the acrylic needs a source. The shadow extends past the bar but
    // samples nothing there, so the grey picture need only cover the panel.
    let r = bar.rect;
    let image = if transparency && !crate::contrast::is_on() {
        let mut picture = Bitmap::new(r.size());
        picture.bgra.fill(0x80);
        Some(renderer.image(&picture)?)
    } else {
        None
    };
    let under = image.as_ref().map(|image| Under {
        image,
        origin: Point {
            x: r.left,
            y: r.top,
        },
        backdrop,
        dim: dim_for_theme(dark),
        hole: &[],
    });
    let margin = dip_to_px(24.0, bar.scale_percent).max(1);
    let mut p = target.begin()?;
    p.translate((margin - r.left) as f32, (margin - r.top) as f32, |p| {
        paint_main_bar(
            p,
            bar,
            dark,
            accent,
            None,
            &Motion::SETTLED,
            backdrop,
            under.as_ref(),
        );
    });
    let done = p.finish();
    // The bar's blurred backdrop of the grey picture goes back to the pool, where the
    // capture's first frame finds a surface of its size.
    backdrop.clear();
    let dev = renderer.dev();
    // SAFETY: a live device of this thread; plain calls that only submit queued work.
    unsafe {
        if let Ok(context) = dev.d3d.GetImmediateContext() {
            context.Flush();
        }
    }
    done
}

const E_INVALIDARG: i32 = windows::Win32::Foundation::E_INVALIDARG.0;

/// `r` moved in by `d` on every side, never turned inside out.
fn inset(r: RectF, d: f32) -> RectF {
    let (mid_x, mid_y) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
    RectF {
        left: (r.left + d).min(mid_x),
        top: (r.top + d).min(mid_y),
        right: (r.right - d).max(mid_x),
        bottom: (r.bottom - d).max(mid_y),
    }
}

/// The dashed white outline and its faint dark edge, in physical pixels.
struct Marks {
    /// Width of the white line.
    width: f32,
    /// Width of the dark edge on each side of it.
    halo: f32,
    /// Its dashes and gaps, in units of `width`.
    dashes: Dashes,
}

impl Marks {
    /// Width of the dark line under the white dashes: `halo` wider on each side.
    fn halo_width(&self) -> f32 {
        self.width + 2.0 * self.halo
    }

    /// The dark line is solid, so on light content the outline reads as white and dark
    /// dashes, and on dark content it barely shows.
    ///
    /// Filled as four bands that do not overlap (what a stroke of the rectangle paints, on
    /// whole pixels): rectangles cost less than a stroke, and bands outside the clip
    /// nothing.
    fn rect_halo(&self, p: &mut Painter<'_>, line: RectF) {
        let half = self.halo_width() / 2.0;
        p.fill_around(line.grow(half), line.grow(-half), HALO);
    }

    fn rect_white(&self, p: &mut Painter<'_>, line: RectF) {
        p.stroke_rect_dashed(line, self.width, self.dashes, WHITE);
    }

    /// The outline centred on `line`.
    fn rect(&self, p: &mut Painter<'_>, line: RectF) {
        self.rect_halo(p, line);
        self.rect_white(p, line);
    }

    /// The outline centred on `line` as `look` says: solid, dashed, or between.
    fn outline(&self, p: &mut Painter<'_>, line: RectF, look: Outline) {
        self.outline_halo(p, line, look.opacity);
        self.outline_white(p, line, look);
    }

    /// The dark edge of [`Marks::outline`], at `opacity`.
    fn outline_halo(&self, p: &mut Painter<'_>, line: RectF, opacity: f32) {
        let half = self.halo_width() / 2.0;
        p.fill_around(line.grow(half), line.grow(-half), faded(HALO, opacity));
    }

    /// The white line of [`Marks::outline`]. Its dashes and gaps always add up to the
    /// selection's, so a gap that grows from nothing opens the line into its dashes; they
    /// step clockwise.
    fn outline_white(&self, p: &mut Painter<'_>, line: RectF, look: Outline) {
        if look.gap <= 0.0 {
            let half = self.width / 2.0;
            p.fill_around(
                line.grow(half),
                line.grow(-half),
                faded(WHITE, look.opacity),
            );
            return;
        }
        let d = self.dashes;
        let period = d.dash + d.gap;
        let gap = d.gap * look.gap.min(1.0);
        let dashes = Dashes {
            dash: period - gap,
            gap,
            offset: d.offset - period * look.step,
        };
        p.stroke_rect_dashed_faded(line, self.width, dashes, WHITE, look.opacity);
    }

    /// The outline through `points`.
    fn path(&self, p: &mut Painter<'_>, points: &[PointF], closed: bool) {
        p.polyline(points, self.halo_width(), HALO, closed);
        p.polyline_dashed(points, self.width, self.dashes, WHITE, closed);
    }

    /// A stretch of an open outline ([`drawing_runs`]), `before` pixels of line after its
    /// start: painted as [`Marks::path`] paints it as part of the whole line, the dash
    /// pattern going on from where the line before it left off.
    fn path_stretch(&self, p: &mut Painter<'_>, line: &[PointF], before: f64) {
        p.polyline(line, self.halo_width(), HALO, false);
        let period = f64::from(self.dashes.dash + self.dashes.gap);
        let into =
            (f64::from(self.dashes.offset) + before / f64::from(self.width)).rem_euclid(period);
        let dashes = Dashes {
            offset: into as f32,
            ..self.dashes
        };
        p.polyline_dashed(line, self.width, dashes, WHITE, false);
    }

    /// How far the outline of a freeform shape paints from its centre line, in pixels:
    /// the dark edge's round ends and joins, or the white line's mitres (up to 10 half
    /// widths from the corner, past which they are bevelled), with a pixel of room.
    fn path_reach(&self) -> f32 {
        (self.halo_width() / 2.0).max(DASHED_MITER_LIMIT * self.width / 2.0) + 1.0
    }
}

/// How an outline looks while it changes ([`SelectionMotion`]).
#[derive(Debug, Clone, Copy)]
struct Outline {
    /// Its gaps as a share of the selection's: 0.0 a solid line, 1.0 the dashes.
    gap: f32,
    /// How far its dashes have stepped clockwise, as a share of one dash and gap.
    step: f32,
    opacity: f32,
}

impl Outline {
    /// The selection's dashes, at rest.
    const DASHED: Outline = Outline {
        gap: 1.0,
        step: 0.0,
        opacity: 1.0,
    };
}

/// How a selected rectangle's marks look while they come in or go.
#[derive(Debug, Clone, Copy)]
struct FrameLook {
    /// The outline; `None`: the handles alone (their outline went on as the line).
    outline: Option<Outline>,
    /// How far the corner brackets have grown out of the corners and the side handles
    /// come in, 0.0 to 1.0.
    grow: f32,
    /// The handles' opacity.
    handles: f32,
}

impl FrameLook {
    /// In full, at rest.
    const SETTLED: FrameLook = FrameLook {
        outline: Some(Outline::DASHED),
        grow: 1.0,
        handles: 1.0,
    };

    /// As `m` has it.
    fn of(m: &SelectionMotion) -> FrameLook {
        let (grow, handles) = m.handles.unwrap_or((1.0, 1.0));
        FrameLook {
            outline: Some(Outline {
                gap: m.gap.unwrap_or(1.0),
                step: m.step.unwrap_or(0.0),
                opacity: 1.0,
            }),
            grow,
            handles,
        }
    }
}

/// `bgra` at `opacity` of its alpha.
fn faded(bgra: [u8; 4], opacity: f32) -> [u8; 4] {
    if opacity >= 1.0 {
        return bgra;
    }
    let [b, g, r, a] = bgra;
    [b, g, r, (f32::from(a) * opacity.max(0.0)).round() as u8]
}

/// The stretches of an open line through the centres of `points` that can paint pixels of
/// `area`, for a frame painted by parts: each a range of `points` with the line's length
/// before its first point. A segment counts when it passes within `reach` of `area`; each
/// stretch takes one segment more at either end, so that its joins near `area` are painted
/// as on the whole line and its own ends (cut where the whole line goes on) paint nothing
/// in `area`. Stretches that would meet are one.
///
/// Every segment is looked at, which costs little next to stroking them all: a shape that
/// comes back across its new end is painted there too.
fn drawing_runs(points: &[Point], area: Rect, reach: f32) -> Vec<(std::ops::Range<usize>, f64)> {
    let Some(last) = points.len().checked_sub(2) else {
        return Vec::new();
    };
    let near = RectF {
        left: area.left as f32 - reach,
        top: area.top as f32 - reach,
        right: area.right as f32 + reach,
        bottom: area.bottom as f32 + reach,
    };
    // Segments by index (segment j joins points j and j + 1), both ends included.
    let mut stretches: Vec<(usize, usize)> = Vec::new();
    for (j, pair) in points.windows(2).enumerate() {
        let (a, b) = (centre(pair[0]), centre(pair[1]));
        let touches = a.x.max(b.x) >= near.left
            && a.x.min(b.x) <= near.right
            && a.y.max(b.y) >= near.top
            && a.y.min(b.y) <= near.bottom;
        if !touches {
            continue;
        }
        let (from, to) = (j.saturating_sub(1), (j + 1).min(last));
        match stretches.last_mut() {
            Some(s) if from <= s.1 + 1 => s.1 = s.1.max(to),
            _ => stretches.push((from, to)),
        }
    }
    let length = |j: usize| {
        let (a, b) = (points[j], points[j + 1]);
        f64::from(b.x - a.x).hypot(f64::from(b.y - a.y))
    };
    let (mut before, mut at) = (0.0, 0);
    stretches
        .into_iter()
        .map(|(from, to)| {
            while at < from {
                before += length(at);
                at += 1;
            }
            (from..to + 2, before)
        })
        .collect()
}

/// The look of a selected rectangle `r` (its outer edge, target pixels) at `scale`
/// percent: the white dashed outline with its dark edge, the corner brackets and the side
/// handles. The editor's crop rectangle has it. While they come in or go, the brackets and
/// handles are grown by `grow` (0.0 to 1.0) as a selected rectangle's grow out of its
/// corners, and every mark is at `opacity`; both 1.0 at rest.
pub(crate) fn paint_selection_marks(
    p: &mut Painter<'_>,
    r: Rect,
    scale: u32,
    grow: f32,
    opacity: f32,
) {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let marks = Marks {
        width: px(OUTLINE_DIP).max(1.0),
        halo: px(HALO_DIP).max(1.0),
        dashes: OUTLINE_DASHES,
    };
    let line = inset(RectF::from(r), marks.width / 2.0);
    let look = FrameLook {
        outline: Some(Outline {
            opacity,
            ..Outline::DASHED
        }),
        grow,
        handles: opacity,
    };
    paint_frame(p, line, &marks, &px, look, None);
}

/// How far [`paint_selection_marks`] paints from the rectangle's edge, either way.
pub(crate) fn selection_marks_reach(scale: u32) -> i32 {
    marks_inner_reach(scale)
}

/// A selected rectangle: the outline centred on `line`, an L-shaped bracket at each corner
/// and a pill-shaped handle at the middle of each side that has room for one, as `look`
/// says while they come in or go. Every dark edge is painted before any white, so the
/// white parts join without a seam. When `snap` is `Some((outer_rect, guides, accent))`, the
/// snapped corner's bracket arm(s) along each landed axis are painted in `accent` faded by
/// `guides.fade`.
fn paint_frame(
    p: &mut Painter<'_>,
    line: RectF,
    marks: &Marks,
    px: &impl Fn(f32) -> f32,
    look: FrameLook,
    snap: Option<(Rect, SnapGuides, [u8; 4])>,
) {
    let thick = px(BRACKET_DIP);
    let (w, h) = (line.right - line.left, line.bottom - line.top);
    // The brackets grow out of the corners: none until their arms have some length.
    let grown = px(BRACKET_ARM_DIP) * look.grow;
    let brackets_shown = grown >= 0.5;
    // The round end adds half the thickness to an arm.
    let arm = (grown - thick / 2.0).max(0.0);
    // On a small selection the brackets meet (also when only a sliver of outline would be
    // left between them); their arms then overlap by the round end, so no notch shows.
    let fit = |side: f32| {
        if side / 2.0 - arm < thick {
            (side / 2.0 + thick / 2.0).min(side)
        } else {
            arm
        }
    };
    let (arm_x, arm_y) = (fit(w), fit(h));
    let brackets = [
        (line.left, line.top, 1.0, 1.0),
        (line.right, line.top, -1.0, 1.0),
        (line.right, line.bottom, -1.0, -1.0),
        (line.left, line.bottom, 1.0, -1.0),
    ]
    .map(|(x, y, sx, sy)| {
        [
            PointF {
                x,
                y: y + sy * arm_y,
            },
            PointF { x, y },
            PointF {
                x: x + sx * arm_x,
                y,
            },
        ]
    });

    // The side handles come in from half their size.
    let size = 0.5 + 0.5 * look.grow;
    let (long, short) = (px(PILL_LENGTH_DIP) * size, px(PILL_DIP) * size);
    let room = 2.0 * px(BRACKET_ARM_DIP) + px(PILL_LENGTH_DIP) + 2.0 * px(PILL_ROOM_DIP);
    let (mid_x, mid_y) = (
        (line.left + line.right) / 2.0,
        (line.top + line.bottom) / 2.0,
    );
    let along_x = |y: f32| RectF {
        left: mid_x - long / 2.0,
        top: y - short / 2.0,
        right: mid_x + long / 2.0,
        bottom: y + short / 2.0,
    };
    let along_y = |x: f32| RectF {
        left: x - short / 2.0,
        top: mid_y - long / 2.0,
        right: x + short / 2.0,
        bottom: mid_y + long / 2.0,
    };
    let halo = marks.halo;
    let mut pills = [RectF::default(); 4];
    let mut pills_len = 0;
    let mut push_pill = |r: RectF| {
        if p.visible(r.grow(halo)) {
            pills[pills_len] = r;
            pills_len += 1;
        }
    };
    if w >= room {
        push_pill(along_x(line.top));
        push_pill(along_x(line.bottom));
    }
    if h >= room {
        push_pill(along_y(line.left));
        push_pill(along_y(line.right));
    }
    let pills = &pills[..pills_len];

    // Only what shows inside the clip (a thin band along an edge, while the selection is
    // resized) is drawn. Build one combined PathGeometry for all shown brackets and reuse it
    // for both the halo and white passes (1 geometry instead of up to 8 per frame); when
    // brackets meet on a small selection, stroking them in one geometry also prevents their
    // dark edges from double-darkening where they overlap.
    let reach = thick / 2.0 + halo;
    let apart = arm_x == arm && arm_y == arm;
    let mut shown = [&[][..]; 4];
    let mut shown_len = 0;
    if brackets_shown {
        for b in &brackets {
            if !apart || p.visible(points_bounds(b.as_slice()).grow(reach)) {
                shown[shown_len] = b.as_slice();
                shown_len += 1;
            }
        }
    }
    let brackets_geom = p.build_polylines(&shown[..shown_len], false);
    let (dark, white) = (faded(HALO, look.handles), faded(WHITE, look.handles));
    if let Some(o) = look.outline {
        marks.outline_halo(p, line, o.opacity);
    }
    if let Some(g) = &brackets_geom {
        p.stroke_path_round(g, thick + 2.0 * halo, dark);
    }
    for r in pills {
        p.fill_round_rect(r.grow(halo), short / 2.0 + halo, dark);
    }
    if let Some(o) = look.outline {
        marks.outline_white(p, line, o);
    }
    // Paint the luminous snapped edge under the corner brackets and side pills so the handles
    // sit cleanly on top. The feathered hairline tails sit strictly outside the rectangle and
    // are painted independently in `paint_overlay_in` so partial repaints cover them too.
    if let Some((outer_rect, guides, accent)) = snap {
        paint_snap_edges(p, outer_rect, true, guides, accent, px);
    }
    if let Some(g) = &brackets_geom {
        p.stroke_path_round(g, thick, white);
    }
    if let Some((_, guides, accent)) = snap
        && brackets_shown
        && guides.fade > 0
    {
        let east = guides.corner.x >= guides.anchor.x;
        let south = guides.corner.y >= guides.anchor.y;
        let idx = match (east, south) {
            (false, false) => 0,
            (true, false) => 1,
            (true, true) => 2,
            (false, true) => 3,
        };
        let b = &brackets[idx];
        let snap_alpha = look.handles * (f32::from(guides.fade) / 255.0);
        let color = faded(accent, snap_alpha);
        if guides.x.is_some() {
            p.round_line(b[0], b[1], thick, color);
        }
        if guides.y.is_some() {
            p.round_line(b[1], b[2], thick, color);
        }
    }
    for r in pills {
        p.fill_round_rect(*r, short / 2.0, white);
    }
}

/// Feathered 1-DIP hairline tail geometry: `(rect, gradient_start, gradient_end, start_alpha)`.
#[derive(Clone, Copy, Default)]
struct SnapTail {
    rect: RectF,
    start: PointF,
    end: PointF,
    alpha: f32,
}

/// Computes the feathered 1-DIP hairline tails extending past both ends of each snapped side of `r`
/// (58 DIP at the active corner, 30 DIP subtle anchor tail at the opposite end).
fn snap_tail_specs(
    r: Rect,
    guides: SnapGuides,
    px: &impl Fn(f32) -> f32,
) -> ([SnapTail; 4], usize) {
    let lw = px(SNAP_TAIL_WIDTH_DIP).max(1.0);
    let active_len = px(SNAP_TAIL_ACTIVE_DIP).max(1.0);
    let anchor_len = px(SNAP_TAIL_ANCHOR_DIP).max(1.0);
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let ex = if east {
        r.right as f32 - lw
    } else {
        r.left as f32
    };
    let ey = if south {
        r.bottom as f32 - lw
    } else {
        r.top as f32
    };
    let mut out = [SnapTail::default(); 4];
    let mut len = 0;
    let mut push = |tail: SnapTail| {
        out[len] = tail;
        len += 1;
    };
    if guides.x.is_some() {
        // Active corner end
        let (top, bottom, sy, ey_pt) = if south {
            (
                r.bottom as f32,
                r.bottom as f32 + active_len,
                r.bottom as f32,
                r.bottom as f32 + active_len,
            )
        } else {
            (
                r.top as f32 - active_len,
                r.top as f32,
                r.top as f32,
                r.top as f32 - active_len,
            )
        };
        push(SnapTail {
            rect: RectF {
                left: ex,
                top,
                right: ex + lw,
                bottom,
            },
            start: PointF {
                x: ex + lw / 2.0,
                y: sy,
            },
            end: PointF {
                x: ex + lw / 2.0,
                y: ey_pt,
            },
            alpha: 0.92,
        });
        // Subtle anchor end
        let (top, bottom, sy, ey_pt) = if south {
            (
                r.top as f32 - anchor_len,
                r.top as f32,
                r.top as f32,
                r.top as f32 - anchor_len,
            )
        } else {
            (
                r.bottom as f32,
                r.bottom as f32 + anchor_len,
                r.bottom as f32,
                r.bottom as f32 + anchor_len,
            )
        };
        push(SnapTail {
            rect: RectF {
                left: ex,
                top,
                right: ex + lw,
                bottom,
            },
            start: PointF {
                x: ex + lw / 2.0,
                y: sy,
            },
            end: PointF {
                x: ex + lw / 2.0,
                y: ey_pt,
            },
            alpha: 0.45,
        });
    }
    if guides.y.is_some() {
        // Active corner end
        let (left, right, sx, ex_pt) = if east {
            (
                r.right as f32,
                r.right as f32 + active_len,
                r.right as f32,
                r.right as f32 + active_len,
            )
        } else {
            (
                r.left as f32 - active_len,
                r.left as f32,
                r.left as f32,
                r.left as f32 - active_len,
            )
        };
        push(SnapTail {
            rect: RectF {
                left,
                top: ey,
                right,
                bottom: ey + lw,
            },
            start: PointF {
                x: sx,
                y: ey + lw / 2.0,
            },
            end: PointF {
                x: ex_pt,
                y: ey + lw / 2.0,
            },
            alpha: 0.92,
        });
        // Subtle anchor end
        let (left, right, sx, ex_pt) = if east {
            (
                r.left as f32 - anchor_len,
                r.left as f32,
                r.left as f32,
                r.left as f32 - anchor_len,
            )
        } else {
            (
                r.right as f32,
                r.right as f32 + anchor_len,
                r.right as f32,
                r.right as f32 + anchor_len,
            )
        };
        push(SnapTail {
            rect: RectF {
                left,
                top: ey,
                right,
                bottom: ey + lw,
            },
            start: PointF {
                x: sx,
                y: ey + lw / 2.0,
            },
            end: PointF {
                x: ex_pt,
                y: ey + lw / 2.0,
            },
            alpha: 0.45,
        });
    }
    (out, len)
}

/// Paints the feathered 1-DIP hairline tails extending past both ends of each snapped side
/// of `r`.
fn paint_snap_tails(
    p: &mut Painter<'_>,
    r: Rect,
    guides: SnapGuides,
    accent: [u8; 4],
    px: &impl Fn(f32) -> f32,
) {
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 {
        return;
    }
    let fade = f32::from(guides.fade) / 255.0;
    let [b, g, red, _] = accent;
    let alpha_u8 = |a: f32| (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    let accent_at = |a: f32| [b, g, red, alpha_u8(a * fade)];
    let (tails, len) = snap_tail_specs(r, guides, px);
    for tail in &tails[..len] {
        let stops = [
            (0.0, accent_at(tail.alpha)),
            (0.35, accent_at(tail.alpha * 0.55)),
            (1.0, [b, g, red, 0]),
        ];
        p.fill_rect_gradient(tail.rect, tail.start, tail.end, &stops);
    }
}

/// Paints Option A luminous snapped edge(s) on `r`: soft multi-pass outer accent bloom
/// (boosting on the 120 ms lock pulse), subtle dark contrast backing, crisp solid accent
/// core, brief white specular flare on lock, and a pinpoint corner-lock dot when both axes
/// snap during a fresh drag (`!handles`).
fn paint_snap_edges(
    p: &mut Painter<'_>,
    r: Rect,
    handles: bool,
    guides: SnapGuides,
    accent: [u8; 4],
    px: &impl Fn(f32) -> f32,
) {
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 {
        return;
    }
    let fade = f32::from(guides.fade) / 255.0;
    let pulse = f32::from(guides.pulse) / 255.0;
    let [b, g, red, _] = accent;
    let alpha_u8 = |a: f32| (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    let accent_at = |a: f32| [b, g, red, alpha_u8(a * fade)];

    // 1. Solid luminous snapped side(s) with soft outer accent bloom and subtle contrast backing.
    let outline_w = px(OUTLINE_DIP).max(1.0);
    let line = inset(RectF::from(r), outline_w / 2.0);
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let cx = if east { line.right } else { line.left };
    let cy = if south { line.bottom } else { line.top };

    let paint_edge = |p: &mut Painter<'_>, a: PointF, z: PointF| {
        // Soft multi-pass outer bloom (no heavy blur allocation, crisp at 240 Hz).
        let bloom_layers = [
            (outline_w + px(5.5 + 3.0 * pulse), 0.10 + 0.10 * pulse),
            (outline_w + px(3.0 + 1.5 * pulse), 0.22 + 0.14 * pulse),
            (outline_w + px(1.2), 0.36 + 0.12 * pulse),
        ];
        for (w, a_val) in bloom_layers {
            p.line(a, z, w, accent_at(a_val));
        }
        // Subtle dark contrast backing so the edge stays crisp on pure white windows.
        p.line(
            a,
            z,
            outline_w + px(1.0).max(1.0),
            [0, 0, 0, alpha_u8(0.22 * fade)],
        );
        // Crisp solid accent core (opaque at rest so dashes underneath never bleed through).
        p.line(a, z, outline_w, accent_at(1.0));
        // Brief white specular flare during the 120 ms lock pulse.
        if pulse > 0.02 {
            p.line(
                a,
                z,
                px(1.0).max(1.0),
                [0xff, 0xff, 0xff, alpha_u8(0.55 * pulse * fade)],
            );
        }
    };

    if guides.x.is_some() {
        paint_edge(
            p,
            PointF { x: cx, y: line.top },
            PointF {
                x: cx,
                y: line.bottom,
            },
        );
    }
    if guides.y.is_some() {
        paint_edge(
            p,
            PointF {
                x: line.left,
                y: cy,
            },
            PointF {
                x: line.right,
                y: cy,
            },
        );
    }

    // 3. Pinpoint luminous corner-lock dot when both X and Y lock during a fresh drag.
    if !handles && guides.x.is_some() && guides.y.is_some() {
        let dot_r = px(SNAP_DOT_DIP).max(2.0);
        let halo_r = dot_r + px(2.5 + 2.0 * pulse);
        let center = PointF { x: cx, y: cy };
        p.fill_ellipse(center, halo_r, halo_r, accent_at(0.38 + 0.28 * pulse));
        p.fill_ellipse(center, dot_r, dot_r, [0xff, 0xff, 0xff, alpha_u8(fade)]);
    }
}

/// Solid arm length of the pre-drag L-corner viewfinder bracket, in DIPs (sized clearly
/// outside Windows' native crosshair so the locked corner is unmistakable).
const SNAP_CORNER_BRACKET_DIP: f32 = 28.0;
/// Feathered extension length past the L-corner bracket (or half-length of a single-axis
/// edge alignment guide), in DIPs.
const SNAP_POINT_ARM_DIP: f32 = 36.0;

/// Paints an unmistakable, silky-smooth pre-drag magnetic target at `guides.pos_qpx` (or
/// `guides.corner`):
/// - When both axes snap (corner lock): a crisp glowing L-corner viewfinder bracket hugging
///   the element's interior quadrant (`guides.dir`), closing smoothly inward as `fade: 0 -> 1`,
///   with feathered alignment extensions, pinpoint corner-lock dot, and a subtle tether line
///   linking the native hardware crosshair (`guides.tether`) to the locked corner.
/// - When one axis snaps (edge lock): a crisp feathered alignment guide along the locked edge
///   with a pinpoint lock dot and optional subtle tether.
fn paint_snap_point(
    p: &mut Painter<'_>,
    guides: SnapGuides,
    accent: [u8; 4],
    px: &impl Fn(f32) -> f32,
) {
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 {
        return;
    }
    let fade = f32::from(guides.fade) / 255.0;
    let pulse = f32::from(guides.pulse) / 255.0;
    let [b, g, red, _] = accent;
    let alpha_u8 = |a: f32| (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    let accent_at = |a: f32| [b, g, red, alpha_u8(a * fade)];

    let (cx, cy) = match guides.pos_qpx {
        Some([qx, qy]) => (qx as f32 * 0.25 + 0.5, qy as f32 * 0.25 + 0.5),
        None => (guides.corner.x as f32 + 0.5, guides.corner.y as f32 + 0.5),
    };

    // Subtle hairline magnetic tether from the live hardware crosshair to the locked point
    // when they are > 2.5 DIP apart, making it visually obvious where clicking will anchor.
    if let Some(raw) = guides.tether {
        let rx = raw.x as f32 + 0.5;
        let ry = raw.y as f32 + 0.5;
        let dx = rx - cx;
        let dy = ry - cy;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist >= px(2.5).max(2.5) {
            let tether_w = px(1.0).max(1.0);
            p.line(
                PointF { x: cx, y: cy },
                PointF { x: rx, y: ry },
                tether_w + px(1.0).max(1.0),
                [0, 0, 0, alpha_u8(0.16 * fade)],
            );
            p.line(
                PointF { x: cx, y: cy },
                PointF { x: rx, y: ry },
                tether_w,
                accent_at(0.55),
            );
        }
    }

    let paint_feather_v = |p: &mut Painter<'_>, x: f32, y0: f32, y1: f32, lw: f32, peak: f32| {
        let top = y0.min(y1);
        let bottom = y0.max(y1);
        let bloom_w = lw + px(2.4 + 1.4 * pulse);
        let bloom_peak = (0.20 + 0.14 * pulse) * peak;
        let bloom_stops = [
            (0.0, accent_at(bloom_peak)),
            (0.4, accent_at(bloom_peak * 0.35)),
            (1.0, [b, g, red, 0]),
        ];
        p.fill_rect_gradient(
            RectF {
                left: x - bloom_w / 2.0,
                top,
                right: x + bloom_w / 2.0,
                bottom,
            },
            PointF { x, y: y0 },
            PointF { x, y: y1 },
            &bloom_stops,
        );
        let core_stops = [
            (0.0, accent_at(peak)),
            (0.45, accent_at(peak * 0.45)),
            (1.0, [b, g, red, 0]),
        ];
        p.fill_rect_gradient(
            RectF {
                left: x - lw / 2.0,
                top,
                right: x + lw / 2.0,
                bottom,
            },
            PointF { x, y: y0 },
            PointF { x, y: y1 },
            &core_stops,
        );
    };

    let paint_feather_h = |p: &mut Painter<'_>, y: f32, x0: f32, x1: f32, lw: f32, peak: f32| {
        let left = x0.min(x1);
        let right = x0.max(x1);
        let bloom_w = lw + px(2.4 + 1.4 * pulse);
        let bloom_peak = (0.20 + 0.14 * pulse) * peak;
        let bloom_stops = [
            (0.0, accent_at(bloom_peak)),
            (0.4, accent_at(bloom_peak * 0.35)),
            (1.0, [b, g, red, 0]),
        ];
        p.fill_rect_gradient(
            RectF {
                left,
                top: y - bloom_w / 2.0,
                right,
                bottom: y + bloom_w / 2.0,
            },
            PointF { x: x0, y },
            PointF { x: x1, y },
            &bloom_stops,
        );
        let core_stops = [
            (0.0, accent_at(peak)),
            (0.45, accent_at(peak * 0.45)),
            (1.0, [b, g, red, 0]),
        ];
        p.fill_rect_gradient(
            RectF {
                left,
                top: y - lw / 2.0,
                right,
                bottom: y + lw / 2.0,
            },
            PointF { x: x0, y },
            PointF { x: x1, y },
            &core_stops,
        );
    };

    let paint_solid_arm = |p: &mut Painter<'_>, a: PointF, z: PointF, w: f32| {
        p.line(
            a,
            z,
            w + px(4.5 + 2.5 * pulse),
            accent_at(0.12 + 0.10 * pulse),
        );
        p.line(
            a,
            z,
            w + px(2.2 + 1.2 * pulse),
            accent_at(0.28 + 0.14 * pulse),
        );
        p.line(a, z, w + px(1.0).max(1.0), [0, 0, 0, alpha_u8(0.32 * fade)]);
        p.line(a, z, w, accent_at(1.0));
        if pulse > 0.02 {
            p.line(
                a,
                z,
                px(1.0).max(1.0),
                [0xff, 0xff, 0xff, alpha_u8(0.55 * pulse * fade)],
            );
        }
    };

    let both = guides.x.is_some() && guides.y.is_some();
    if both {
        // Autofocus-style L-corner viewfinder closing smoothly onto the exact corner pixel.
        let [dx, dy] = guides.dir;
        let bracket = px(SNAP_CORNER_BRACKET_DIP).max(12.0) * (0.65 + 0.35 * fade);
        let tail = px(SNAP_POINT_ARM_DIP).max(18.0) * (0.5 + 0.5 * fade);
        let settle = (1.0 - fade) * px(3.5);
        let bx = cx - f32::from(dx) * settle;
        let by = cy - f32::from(dy) * settle;
        let arm_w = px(2.0).max(2.0);
        let tail_w = px(1.25).max(1.25);

        if dx != 0 && dy != 0 {
            let hx = bx + f32::from(dx) * bracket;
            let vy = by + f32::from(dy) * bracket;
            // Feathered alignment extensions along both snapped edges.
            paint_feather_h(p, by, hx, hx + f32::from(dx) * tail, tail_w, 0.78);
            paint_feather_v(p, bx, vy, vy + f32::from(dy) * tail, tail_w, 0.78);
            // Subtle short back-ticks so the intersection reads crisply from outside the card too.
            paint_feather_h(p, by, bx, bx - f32::from(dx) * (tail * 0.4), tail_w, 0.42);
            paint_feather_v(p, bx, by, by - f32::from(dy) * (tail * 0.4), tail_w, 0.42);
            // Crisp solid glowing L-bracket hugging the corner.
            paint_solid_arm(p, PointF { x: bx, y: by }, PointF { x: hx, y: by }, arm_w);
            paint_solid_arm(p, PointF { x: bx, y: by }, PointF { x: bx, y: vy }, arm_w);
        } else {
            // Symmetric intersection (+ divider cross): glowing centered viewfinder ticks.
            let half_arm = bracket * 0.75;
            paint_feather_h(
                p,
                cy,
                cx - half_arm,
                cx - half_arm - tail * 0.7,
                tail_w,
                0.72,
            );
            paint_feather_h(
                p,
                cy,
                cx + half_arm,
                cx + half_arm + tail * 0.7,
                tail_w,
                0.72,
            );
            paint_feather_v(
                p,
                cx,
                cy - half_arm,
                cy - half_arm - tail * 0.7,
                tail_w,
                0.72,
            );
            paint_feather_v(
                p,
                cx,
                cy + half_arm,
                cy + half_arm + tail * 0.7,
                tail_w,
                0.72,
            );
            paint_solid_arm(
                p,
                PointF {
                    x: cx - half_arm,
                    y: cy,
                },
                PointF {
                    x: cx + half_arm,
                    y: cy,
                },
                arm_w,
            );
            paint_solid_arm(
                p,
                PointF {
                    x: cx,
                    y: cy - half_arm,
                },
                PointF {
                    x: cx,
                    y: cy + half_arm,
                },
                arm_w,
            );
        }

        // Pinpoint luminous corner-lock dot right on the exact locked corner pixel.
        let dot_r = px(SNAP_DOT_DIP).max(2.25) * (0.6 + 0.4 * fade);
        let halo_r = dot_r + px(2.8 + 2.2 * pulse) * fade;
        let center = PointF { x: cx, y: cy };
        p.fill_ellipse(center, halo_r, halo_r, accent_at(0.36 + 0.28 * pulse));
        p.fill_ellipse(
            center,
            dot_r + px(0.75).max(0.75),
            dot_r + px(0.75).max(0.75),
            [0, 0, 0, alpha_u8(0.35 * fade)],
        );
        p.fill_ellipse(center, dot_r, dot_r, [0xff, 0xff, 0xff, alpha_u8(fade)]);
    } else {
        // Single-axis edge lock: feathered luminous alignment rail + crisp lock pip.
        let arm = px(SNAP_POINT_ARM_DIP).max(18.0) * (0.55 + 0.45 * fade);
        let lw = px(1.5).max(1.5);
        if guides.x.is_some() {
            paint_feather_v(p, cx, cy, cy - arm, lw, 0.88);
            paint_feather_v(p, cx, cy, cy + arm, lw, 0.88);
        }
        if guides.y.is_some() {
            paint_feather_h(p, cy, cx, cx - arm, lw, 0.88);
            paint_feather_h(p, cy, cx, cx + arm, lw, 0.88);
        }
        let pip_r = px(SNAP_DOT_DIP * 0.78).max(1.75) * (0.6 + 0.4 * fade);
        let halo_r = pip_r + px(2.0 + 1.5 * pulse) * fade;
        let center = PointF { x: cx, y: cy };
        p.fill_ellipse(center, halo_r, halo_r, accent_at(0.30 + 0.24 * pulse));
        p.fill_ellipse(center, pip_r, pip_r, [0xff, 0xff, 0xff, alpha_u8(fade)]);
    }
}

/// Area covered by [`paint_snap_point`].
fn snap_point_area(guides: SnapGuides, scale: u32) -> Option<Rect> {
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 {
        return None;
    }
    let (cx, cy) = match guides.pos_qpx {
        Some([qx, qy]) => (qx.div_euclid(4), qy.div_euclid(4)),
        None => (guides.corner.x, guides.corner.y),
    };
    let pad = dip_to_px(
        SNAP_CORNER_BRACKET_DIP + SNAP_POINT_ARM_DIP + SNAP_BLOOM_REACH_DIP + 4.0,
        scale,
    )
    .max(36)
        + 6;
    let mut area = Rect {
        left: cx.saturating_sub(pad),
        top: cy.saturating_sub(pad),
        right: cx.saturating_add(pad),
        bottom: cy.saturating_add(pad),
    };
    if let Some(raw) = guides.tether {
        let tpad = dip_to_px(4.0, scale).max(4);
        area = area.union(&Rect {
            left: raw.x.saturating_sub(tpad),
            top: raw.y.saturating_sub(tpad),
            right: raw.x.saturating_add(tpad),
            bottom: raw.y.saturating_add(tpad),
        });
    }
    Some(area)
}

/// Area covered by [`paint_snap_guides`] (snapped side bloom, feathered tails, and snapped
/// corner bracket/dot).
fn snap_guides_area(r: Rect, guides: SnapGuides, scale: u32) -> Option<Rect> {
    if (guides.x.is_none() && guides.y.is_none()) || guides.fade == 0 {
        return None;
    }
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let bloom_pad = dip_to_px(SNAP_BLOOM_REACH_DIP + OUTLINE_DIP, scale).max(2) + 3;
    let mut area = Rect::default();
    let (tails, len) = snap_tail_specs(r, guides, &px);
    for tail in &tails[..len] {
        area = area.union(&grow_px(outer(tail.rect), 2));
    }
    let east = guides.corner.x >= guides.anchor.x;
    let south = guides.corner.y >= guides.anchor.y;
    let cx = if east { r.right } else { r.left };
    let cy = if south { r.bottom } else { r.top };
    if guides.x.is_some() {
        area = area.union(&Rect {
            left: cx.saturating_sub(bloom_pad),
            top: r.top.saturating_sub(bloom_pad),
            right: cx.saturating_add(bloom_pad),
            bottom: r.bottom.saturating_add(bloom_pad),
        });
    }
    if guides.y.is_some() {
        area = area.union(&Rect {
            left: r.left.saturating_sub(bloom_pad),
            top: cy.saturating_sub(bloom_pad),
            right: r.right.saturating_add(bloom_pad),
            bottom: cy.saturating_add(bloom_pad),
        });
    }
    let arm = dip_to_px(BRACKET_ARM_DIP, scale) + marks_reach(scale);
    let corner = Rect {
        left: cx.saturating_sub(arm),
        top: cy.saturating_sub(arm),
        right: cx.saturating_add(arm),
        bottom: cy.saturating_add(arm),
    };
    area = area.union(&corner);
    (!area.is_empty()).then_some(area)
}

/// The bounds of `points`.
fn points_bounds(points: &[PointF]) -> RectF {
    points.iter().fold(
        RectF {
            left: f32::MAX,
            top: f32::MAX,
            right: f32::MIN,
            bottom: f32::MIN,
        },
        |r, q| RectF {
            left: r.left.min(q.x),
            top: r.top.min(q.y),
            right: r.right.max(q.x),
            bottom: r.bottom.max(q.y),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn covered_by(parts: &[Rect], p: Point) -> bool {
        parts.iter().any(|r| r.contains(p))
    }

    fn pt(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    #[test]
    fn a_new_end_far_from_the_line_is_one_stretch_from_its_last_segment() {
        // A line along y = 100, 10 px a segment, then up to (95, 60).
        let mut points: Vec<Point> = (0..10).map(|i| pt(i * 10, 100)).collect();
        points.push(pt(95, 60));
        // Only the new segment (9) reaches the part; the stretch takes segment 8 too,
        // for the join: points 8 to 10, after 80 px of line.
        let runs = drawing_runs(&points, rect(90, 55, 100, 70), 3.0);
        assert_eq!(runs.len(), 1, "{runs:?}");
        let (range, before) = &runs[0];
        assert_eq!(range.clone(), 8..11);
        assert!((before - 80.0).abs() < 1e-9, "{before}");
    }

    #[test]
    fn a_line_coming_back_across_the_part_makes_two_stretches() {
        // Out along y = 100, back along y = 160, then up across the start.
        let mut points: Vec<Point> = (0..20).map(|i| pt(i * 10, 100)).collect();
        points.extend((0..20).rev().map(|i| pt(i * 10, 160)));
        points.push(pt(5, 40));
        let runs = drawing_runs(&points, rect(0, 40, 12, 110), 3.0);
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert_eq!(runs[0].0.start, 0);
        assert_eq!(runs[0].1, 0.0);
        assert_eq!(runs[1].0.end, points.len());
        // Nothing far from the part, and fewer than 2 points paint nothing.
        assert!(drawing_runs(&points, rect(500, 500, 510, 510), 3.0).is_empty());
        assert!(drawing_runs(&points[..1], rect(0, 0, 1000, 1000), 3.0).is_empty());
    }

    #[test]
    fn a_rectangle_selection_change_dirties_nothing_away_from_bars() {
        // Rectangle selection outlines, shadows and handles are owned by the compositor's
        // selection line: moving a rectangle with no bars overlapping it dirties no pixels
        // on the marks layer.
        let reach = marks_reach(150);
        let (from, to) = (rect(0, 0, 1600, 1000), rect(2000, 900, 3600, 1900));
        let mut parts = Vec::new();
        mark_parts(&Mark::Rect(from), &Mark::Rect(to), reach, &[], &mut parts);
        assert!(parts.is_empty(), "{parts:?}");
    }

    #[test]
    fn a_grown_rectangle_changes_only_bands_around_both_edges() {
        let (a, b) = (rect(100, 100, 500, 400), rect(100, 100, 520, 410));
        let mut parts = Vec::new();
        rect_change(a, b, 10, &mut parts);
        // Deep inside both, and far outside both, nothing changes.
        assert!(!covered_by(&parts, Point { x: 300, y: 250 }));
        assert!(!covered_by(&parts, Point { x: 700, y: 700 }));
        // Along every edge of either, it does.
        for p in [(100, 250), (300, 100), (505, 250), (515, 250), (300, 405)] {
            assert!(covered_by(&parts, Point { x: p.0, y: p.1 }), "{p:?}");
        }
    }

    #[test]
    fn rectangles_far_apart_change_each_on_its_own() {
        let mut parts = Vec::new();
        rect_change(
            rect(0, 0, 100, 100),
            rect(900, 900, 1000, 1000),
            5,
            &mut parts,
        );
        assert_eq!(parts, [rect(-5, -5, 105, 105), rect(895, 895, 1005, 1005)]);
    }

    #[test]
    fn merging_joins_parts_whose_box_adds_little() {
        let merged = merge(vec![
            rect(0, 0, 10, 10),
            rect(1, 1, 11, 11),
            rect(100, 0, 110, 10),
        ]);
        assert_eq!(merged.len(), 2);
        assert!(merged.contains(&rect(0, 0, 11, 11)));
        assert!(merged.contains(&rect(100, 0, 110, 10)));
    }

    fn any_rect() -> impl Strategy<Value = Rect> {
        (0..400i32, 0..400i32, 1..200i32, 1..200i32)
            .prop_map(|(x, y, w, h)| rect(x, y, x + w, y + h))
    }

    #[test]
    fn a_label_in_the_corner_does_not_join_the_edge_bands() {
        // A selection from (300, 40) to (3500, 1950) whose top edge moved down by 3: the
        // bands along its edges, and the size label inside its top-left corner, touching
        // the top and left bands.
        let mut parts = Vec::new();
        rect_change(
            rect(300, 40, 3500, 1950),
            rect(300, 43, 3500, 1950),
            14,
            &mut parts,
        );
        parts.extend([rect(296, 48, 447, 92), rect(296, 51, 447, 95)]);
        let merged = merge(parts);
        let covered: u64 = merged.iter().map(area).sum();
        assert!(covered < 3200 * 1910 / 10, "{merged:?}");
        // The two labels, nearly the same, become one.
        assert_eq!(merged.len(), 5, "{merged:?}");
    }

    /// The pixels of `monitor` the bands cover, each at most once.
    fn band_cover(bands: &[Rect; 4], monitor: Rect) -> Vec<Vec<u8>> {
        let (w, h) = (monitor.width() as usize, monitor.height() as usize);
        let mut cover = vec![vec![0u8; w]; h];
        for b in bands {
            assert!(b.is_empty() || b.intersect(&monitor) == Some(*b), "{b:?}");
            for y in b.top..b.bottom {
                for x in b.left..b.right {
                    cover[(y - monitor.top) as usize][(x - monitor.left) as usize] += 1;
                }
            }
        }
        cover
    }

    #[test]
    fn the_bands_cover_the_monitor_outside_the_hole_exactly() {
        // Monitors at the origin and away from it (left of and above the primary).
        for monitor in [
            rect(0, 0, 64, 48),
            rect(-64, -20, 0, 28),
            rect(1920, 300, 1984, 348),
        ] {
            let (l, t, r, b) = (monitor.left, monitor.top, monitor.right, monitor.bottom);
            let holes = [
                // Inside, touching each edge, at a corner, over all of it and past it.
                rect(l + 10, t + 5, l + 30, t + 20),
                rect(l, t + 5, l + 30, t + 20),
                rect(l + 10, t, l + 30, t + 20),
                rect(l + 10, t + 5, r, t + 20),
                rect(l + 10, t + 5, l + 30, b),
                rect(l, t, l + 1, t + 1),
                rect(r - 1, b - 1, r, b),
                monitor,
                rect(l - 100, t - 100, r + 100, b + 100),
                rect(l - 5, t + 3, l + 7, b + 9),
            ];
            for hole in holes {
                let bands = bands_around(monitor, Some(hole));
                let cover = band_cover(&bands, monitor);
                for y in t..b {
                    for x in l..r {
                        let n = cover[(y - t) as usize][(x - l) as usize];
                        let inside = hole.contains(Point { x, y });
                        assert_eq!(
                            n,
                            u8::from(!inside),
                            "({x}, {y}) for {hole:?} on {monitor:?}"
                        );
                    }
                }
            }
            // No hole, or one on another monitor: the first band is the whole monitor.
            let other = rect(r + 10, t, r + 50, b);
            for hole in [None, Some(other), Some(rect(l, t, l, b))] {
                let bands = bands_around(monitor, hole);
                assert_eq!(bands[0], monitor);
                assert!(bands[1..].iter().all(Rect::is_empty), "{bands:?}");
            }
        }
    }

    #[test]
    fn zone_landing_dirties_bar_only_where_acrylic_panel_actually_changes() {
        let monitor = Monitor {
            id: MonitorId(1),
            bounds: rect(0, 0, 1920, 1080),
            scale_percent: 150,
            hdr: false,
        };
        let layout = Layout::new(vec![monitor.clone()]).unwrap();
        let bar = crate::controls::capture_bar(&monitor, Mode::Rectangle, true, true, false, true);
        let backdrop = Backdrop::new(0.48);
        let fp = |zone: Option<Rect>, transparency: bool| {
            let mut selection = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 8);
            selection.set_zone(zone);
            let view = OverlayView {
                selection: &selection,
                bar: &bar,
                strip: None,
                focus: None,
                monitor: monitor.bounds,
                dim: 0.48,
                size_label: None,
                dark: true,
                accent: [0xd4, 0x78, 0x00, 0xff],
                motion: &Motion::SETTLED,
                backdrop: &backdrop,
                transparency,
                exiting: false,
                markup: MarkupView::default(),
            };
            footprint(&view)
        };

        // 1. Zone lands 10 px below the capture bar (inside its 72 px shadow, outside acrylic):
        //    no marks layer pixel changes -> empty dirty list.
        let far_below = rect(200, 400, 900, 700);
        let near_below = rect(200, bar.rect.bottom + 10, 1400, 800);
        assert_eq!(
            changed_parts(
                Some(&fp(Some(far_below), true)),
                &fp(Some(near_below), true)
            ),
            Changed::Parts(Vec::new()),
            "zone inside bar shadow but outside bar acrylic must not dirty bar"
        );

        // 2. Nested zones that both cover the capture bar (maximized window -> client area):
        //    the capture bar's acrylic stays lit in both -> empty dirty list.
        let outer_win = rect(0, 0, 1920, 1080);
        let inner_pane = rect(0, 0, 1920, 1000);
        assert_eq!(
            changed_parts(
                Some(&fp(Some(outer_win), true)),
                &fp(Some(inner_pane), true)
            ),
            Changed::Parts(Vec::new()),
            "nested zones both covering capture bar must not dirty bar"
        );

        // 3. Zone crossing the capture bar's acrylic interior dirties the exact intersected slice
        //    when transparency is enabled, and nothing when transparency is off.
        let crossing = rect(
            bar.rect.left - 40,
            bar.rect.top + 10,
            bar.rect.right + 40,
            600,
        );
        let expected_slice = crossing.intersect(&bar.rect).unwrap();
        assert_eq!(
            changed_parts(Some(&fp(Some(far_below), true)), &fp(Some(crossing), true)),
            Changed::Parts(vec![expected_slice]),
            "zone crossing bar acrylic must dirty only the intersected acrylic slice"
        );
        assert_eq!(
            changed_parts(
                Some(&fp(Some(far_below), false)),
                &fp(Some(crossing), false)
            ),
            Changed::Parts(Vec::new()),
            "with transparency off, solid bar never depends on the hole"
        );
    }

    #[test]
    fn a_ring_is_the_pixels_near_an_edge() {
        let r = rect(100, 100, 300, 200);
        let (bands, n) = ring(r, 10);
        let bands = &bands[..n];
        assert_eq!(bands.len(), 4);
        let covered = |x, y| bands.iter().any(|b| b.contains(Point { x, y }));
        for (x, y) in [
            (90, 90),
            (309, 209),
            (200, 95),
            (105, 150),
            (295, 150),
            (200, 205),
        ] {
            assert!(covered(x, y), "({x}, {y})");
        }
        for (x, y) in [(200, 150), (89, 150), (200, 211), (111, 111)] {
            assert!(!covered(x, y), "({x}, {y})");
        }
        // Too small for an inside: all of it, grown.
        let (small, small_n) = ring(rect(0, 0, 15, 15), 8);
        assert_eq!(&small[..small_n], &[rect(-8, -8, 23, 23)]);
    }

    fn stroke(points: &[Point], closed: bool) -> Stroke {
        Stroke::new(points, bounds(points).unwrap(), closed)
    }

    fn line(n: i32) -> Vec<Point> {
        (0..n)
            .map(|i| Point {
                x: i * 10,
                y: i % 7,
            })
            .collect()
    }

    #[test]
    fn a_shape_being_drawn_changes_at_its_new_end_only() {
        let (a, b) = (line(100), line(103));
        let grown = stroke(&b, false);
        let new = grew(&stroke(&a, false), &grown).unwrap();
        // Its last segment before, and the points added.
        assert_eq!(new, &b[98..]);
        // Selected, or another shape: not grown.
        assert!(grew(&stroke(&a, false), &stroke(&b, true)).is_none());
        let other: Vec<Point> = b.iter().map(|p| Point { y: p.y + 1, ..*p }).collect();
        assert!(grew(&stroke(&a, false), &stroke(&other, false)).is_none());
        // More added than the footprint keeps: the whole shape counts as changed.
        let far = line(100 + TAIL as i32);
        assert!(grew(&stroke(&a, false), &stroke(&far, false)).is_none());
        let mut parts = Vec::new();
        mark_parts(
            &Mark::Points(stroke(&a, false)),
            &Mark::Points(stroke(&far, false)),
            2,
            &[None, None, None],
            &mut parts,
        );
        assert!(parts.iter().any(|r| r.contains(Point { x: 0, y: 0 })));
    }

    #[test]
    fn a_short_shape_keeps_all_its_points() {
        let a = line(3);
        let s = stroke(&a, false);
        assert_eq!(s.since(0), Some(&a[..]));
        assert_eq!(s.at(2), Some(a[2]));
        assert_eq!(s.at(3), None);
        assert_eq!(grew(&stroke(&a[..1], false), &s), Some(&a[..]));
    }

    #[test]
    fn tooltip_change_dirties_only_tooltip_slot_not_bar_or_strip() {
        let mon_rect = rect(0, 0, 1920, 1080);
        let mon = Monitor {
            id: MonitorId(0),
            bounds: mon_rect,
            scale_percent: 100,
            hdr: false,
        };
        let Ok(layout) = Layout::new(vec![mon.clone()]) else {
            return;
        };
        let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 0);
        let bar = capture_bar(&mon, Mode::Rectangle, false, false, false, false);
        let strip = crate::controls::selection_strip(&mon, rect(200, 300, 700, 650));
        let tip_a = Tooltip {
            text: std::borrow::Cow::Borrowed("Copy"),
            rect: rect(1200, 800, 1260, 828),
            crumb: None,
        };
        let tip_b = Tooltip {
            text: std::borrow::Cow::Borrowed("Save"),
            rect: rect(1300, 800, 1360, 828),
            crumb: None,
        };
        let backdrop = Backdrop::new(0.48);
        let fp = |tip: &Tooltip| {
            footprint(&OverlayView {
                selection: &selection,
                bar: &bar,
                strip: Some(&strip),
                focus: None,
                monitor: mon_rect,
                dim: 0.48,
                size_label: None,
                dark: true,
                accent: [0xd4, 0x78, 0x00, 0xff],
                motion: Motion::settled(),
                backdrop: &backdrop,
                transparency: true,
                exiting: false,
                markup: MarkupView {
                    tooltip: Some(tip),
                    ..MarkupView::default()
                },
            })
        };
        let changed = changed_parts(Some(&fp(&tip_a)), &fp(&tip_b));
        let Changed::Parts(parts) = changed else {
            assert_eq!(changed, Changed::Parts(Vec::new()));
            return;
        };
        assert!(!parts.is_empty());
        assert!(
            parts.iter().all(|p| p.intersect(&bar.rect).is_none()),
            "capture bar should not dirty on tooltip change: {parts:?}"
        );
        assert!(
            parts.iter().all(|p| p.intersect(&strip.rect).is_none()),
            "strip should not dirty on tooltip change: {parts:?}"
        );
    }

    #[test]
    fn prepare_picker_overlay_warms_picker_without_markup_toolbars() {
        use crate::controls::{ColorFormat, color_picker_bar_for};
        let mon_rect = rect(0, 0, 1280, 720);
        let monitor = Monitor {
            id: MonitorId(1),
            bounds: mon_rect,
            scale_percent: 100,
            hdr: false,
        };
        let bar = color_picker_bar_for(&monitor, [0; 4], ColorFormat::Hex, false, false);
        let layout = Layout::new(vec![monitor]).unwrap();
        let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let bg = Bitmap::new(Size { w: 1280, h: 720 });
        let img = r.image(&bg).unwrap();
        let mut target = r.offscreen(Size { w: 1280, h: 720 }).unwrap();
        let backdrop_picker = Backdrop::new(0.0);
        let backdrop_full = Backdrop::new(0.0);
        let mut run = |backdrop: &Backdrop, full: bool| {
            let view = OverlayView {
                selection: &selection,
                bar: &bar,
                strip: None,
                focus: None,
                monitor: mon_rect,
                dim: 0.0,
                size_label: None,
                dark: true,
                accent: [0xd4, 0x78, 0x00, 0xff],
                motion: Motion::settled(),
                backdrop,
                transparency: false,
                exiting: false,
                markup: MarkupView::default(),
            };
            let mut p = target.begin().unwrap();
            if full {
                prepare_overlay_with(&mut p, &img, &view, RecordAction::Hidden);
            } else {
                prepare_picker_overlay(&mut p, &img, &view);
            }
            p.finish().unwrap();
        };
        run(&backdrop_picker, false);
        run(&backdrop_full, true);
        let picker_shadows = backdrop_picker.shadows_made();
        let full_shadows = backdrop_full.shadows_made();
        assert!(picker_shadows > 0, "must still warm picker shadows");
        assert!(
            picker_shadows < full_shadows,
            "prepare_picker_overlay ({picker_shadows}) must skip unreachable markup/lens/Back shadows ({full_shadows})"
        );
    }

    proptest! {
        #[test]
        fn merged_parts_cover_every_part(
            parts in prop::collection::vec(any_rect(), 0..14)
        ) {
            let merged = merge(parts.clone());
            prop_assert!(merged.len() <= MAX_PARTS);
            for p in &parts {
                prop_assert!(
                    merged.iter().any(|m| m.union(p) == *m),
                    "{p:?} not inside one of {merged:?}"
                );
            }
        }

        #[test]
        fn a_selection_change_covers_every_pixel_of_the_marks_that_can_change(
            a in any_rect(),
            b in any_rect(),
            bar in any_rect(),
            reach in 1..12i32,
            x in -20..620i32,
            y in -20..620i32,
        ) {
            let mut parts = Vec::new();
            mark_parts(&Mark::Rect(a), &Mark::Rect(b), reach, &[Some(bar), None, None], &mut parts);
            let p = Point { x, y };
            // On the marks layer, a rectangular selection's outline, shadow and handles live
            // in the compositor's selection line, so only pixels under the bar where the hole
            // changed (acrylic dimmed vs undimmed) change on `marks`.
            let under_bar = bar.contains(p) && a.contains(p) != b.contains(p);
            if under_bar {
                prop_assert!(covered_by(&parts, p), "{p:?} for {a:?} -> {b:?}, parts {parts:?}");
            }
            if !bar.contains(p) {
                prop_assert!(!covered_by(&parts, p), "{p:?} for {a:?} -> {b:?}, parts {parts:?}");
            }
        }

        #[test]
        fn a_rectangle_change_covers_every_pixel_that_can_change(
            a in any_rect(),
            b in any_rect(),
            reach in 1..12i32,
            x in -20..620i32,
            y in -20..620i32,
        ) {
            let mut parts = Vec::new();
            rect_change(a, b, reach, &mut parts);
            let p = Point { x, y };
            // A pixel changes when it is inside one and not the other (the dim), or within
            // `reach` of either's edge (the marks).
            let near_edge = |r: Rect| grow_px(r, reach).contains(p) && !grow_px(r, -reach).contains(p);
            let may_change = a.contains(p) != b.contains(p) || near_edge(a) || near_edge(b);
            if may_change {
                prop_assert!(covered_by(&parts, p), "{p:?} for {a:?} -> {b:?}, parts {parts:?}");
            }
        }
    }
}
