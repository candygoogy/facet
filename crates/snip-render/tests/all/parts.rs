//! Painting only what changed in the overlay's marks layer: a frame painted part by part
//! over the one before must come out as the same frame painted whole. Off-screen, on the
//! software backend, over a made-up picture (never a capture).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]
#![allow(clippy::panic, reason = "a test fails by panicking")]

use crate::common::{paint_offscreen, rect};
use std::sync::Arc;
use std::time::Instant;

use snip_draw::{Color, Document, Object, Stroke, default_style};
use snip_geometry::{
    Bitmap, Layout, Mode, Monitor, MonitorId, Point, PointF, Pointer, Rect, Selection, Size,
    WindowInfo,
};
use snip_render::{
    Backdrop, Backend, Bar, Blend, Changed, Chip, ChipsView, ColorFormat, ControlId, ControlState,
    DrawingView, ExtractorView, Flyout, FlyoutKind, Highlights, LensView, LensZoom, LinePiece,
    MarkupView, Motion, OverlayView, Renderer, START_OVER_HINT, SelectionAnimations,
    SelectionHandlePieces, SelectionLineView, SelectionMotion, TextView, Tooltip, WordLines,
    capture_bar, changed_parts, color_picker_bar, flyout, footprint, handles_template_for,
    hint_beside, lens, line_pieces, line_template, paint_dash_strip, paint_highlight, paint_marks,
    paint_marks_parts, paint_overlay, paint_selection_base, paint_selection_handles,
    paint_selection_snap, paint_underlay, paint_underlay_parts, qr_chip,
    selection_base_template_for, selection_dash_pieces, selection_dash_spec,
    selection_handle_pieces, selection_line_of, selection_snap_pieces, selection_snap_template,
    selection_strip, tooltip_for, underlay_changed_parts, underlay_footprint,
};
use snip_text::{Line, Recognised, Word, WordIndex};

const W: u32 = 1280;
const H: u32 = 800;
const MONITOR: Rect = Rect {
    left: 0,
    top: 0,
    right: W as i32,
    bottom: H as i32,
};

fn monitor() -> Monitor {
    Monitor {
        id: MonitorId(1),
        bounds: MONITOR,
        scale_percent: 125,
        hdr: false,
    }
}

/// A gradient with a hard-edged checker, so any stale or shifted pixel shows.
fn pattern() -> Bitmap {
    let mut b = Bitmap::new(Size { w: W, h: H });
    for y in 0..H {
        for x in 0..W {
            let check = ((x / 16) + (y / 16)) % 2 == 0;
            let rgb = [
                (x * 255 / W) as u8,
                (y * 255 / H) as u8,
                if check { 0xe0 } else { 0x30 },
            ];
            let at = ((y * W + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 0xff]);
        }
    }
    b
}

/// One frame's state.
#[derive(Clone)]
struct Frame {
    selection: Selection,
    bar: Bar,
    strip: Option<Bar>,
    focus: Option<ControlId>,
    label: Option<String>,
    /// Quick markup's drawing, its revision and what changed since the frame before.
    doc: Document,
    revision: u64,
    dirty: Option<Rect>,
    flyout: Option<Flyout>,
    pinned_format: Option<Flyout>,
    /// The flyout's rows blending and its knobs sliding.
    flyout_blends: Vec<Blend>,
    knobs: Vec<(ControlId, snip_render::SwitchLook)>,
    /// The selection's border flash, and the start-over hint.
    flash: Option<f32>,
    hint: Option<Tooltip>,
    hint_fade: Option<f32>,
    /// A bar button's tooltip.
    tooltip: Option<Tooltip>,
    /// Scan text's QR chips, and the code outlined for the chip under the pointer.
    chips: Vec<Chip>,
    outline: Option<Rect>,
    /// Scan text's words and their lines, where the read picture's top-left lies, the
    /// words selected and the revision of both.
    words: Option<(Arc<Recognised>, Arc<WordLines>, Point)>,
    selected: Option<(WordIndex, WordIndex)>,
    hovered: Option<WordIndex>,
    text_revision: u64,
    /// The highlights' and the chips' fades in, and what went and still fades out.
    words_fade: Option<f32>,
    words_ghost: Option<(Arc<Highlights>, f32)>,
    chips_fade: Vec<(ControlId, f32)>,
    chips_ghost: Vec<(Arc<Chip>, f32)>,
    /// The lens while selecting, and the size label's fade as it steps aside.
    lens: Option<LensView>,
    label_fade: Option<f32>,
    snap_guides: Option<snip_render::SnapGuides>,
    exiting: bool,
    record_morph: Option<snip_render::RecordMorph>,
    toolbar_morph: Option<snip_render::StripMorph>,
    exiting_marks_fade: Option<f32>,
    marks: SelectionMotion,
    selection_on_marks: bool,
}

impl Frame {
    fn new(mode: Mode, windows: Vec<WindowInfo>) -> Frame {
        let layout = Layout::new(vec![monitor()]).unwrap();
        Frame {
            selection: Selection::new(mode, layout, windows, 10),
            bar: capture_bar(&monitor(), mode, true, false, false, false),
            strip: None,
            focus: None,
            label: None,
            doc: Document::new(Size { w: W, h: H }),
            revision: 0,
            dirty: None,
            flyout: None,
            pinned_format: None,
            flyout_blends: Vec::new(),
            knobs: Vec::new(),
            flash: None,
            hint: None,
            hint_fade: None,
            tooltip: None,
            chips: Vec::new(),
            outline: None,
            words: None,
            selected: None,
            hovered: None,
            text_revision: 0,
            words_fade: None,
            words_ghost: None,
            chips_fade: Vec::new(),
            chips_ghost: Vec::new(),
            lens: None,
            label_fade: None,
            snap_guides: None,
            exiting: false,
            record_morph: None,
            toolbar_morph: None,
            exiting_marks_fade: None,
            marks: SelectionMotion::SETTLED,
            selection_on_marks: false,
        }
    }

    /// `o` added to the drawing, its area marked changed.
    fn draw(mut self, o: Object) -> Frame {
        let b = snip_draw::bounds(&o);
        self.doc.add(o);
        self.revision += 1;
        self.dirty = Some(Rect {
            left: b.left.floor() as i32 - 1,
            top: b.top.floor() as i32 - 1,
            right: b.right.ceil() as i32 + 1,
            bottom: b.bottom.ceil() as i32 + 1,
        });
        self
    }

    /// The pointer events, and the size label of a rectangle, as the overlay sets it.
    fn pointer(mut self, events: &[Pointer]) -> Frame {
        for e in events {
            self.selection.on_pointer(*e);
        }
        let r = self.selection.region().and_then(|r| match r {
            snip_geometry::Region::Rect(r) => Some(*r),
            snip_geometry::Region::Path(_) => None,
        });
        self.label = r
            .or_else(|| self.selection.dragging_rect())
            .map(|r| format!("{} x {}", r.width(), r.height()));
        self
    }

    fn motion(&self) -> Motion {
        Motion {
            border_flash: self.flash,
            hint_fade: self.hint_fade,
            words_fade: self.words_fade,
            words_ghost: self.words_ghost.clone(),
            chips_fade: self.chips_fade.clone(),
            chips_ghost: self.chips_ghost.clone(),
            flyout_blends: self.flyout_blends.clone(),
            knobs: self.knobs.clone(),
            record_morph: self.record_morph.clone(),
            toolbar_morph: self.toolbar_morph.clone(),
            exiting_marks_fade: self.exiting_marks_fade,
            marks: self.marks,
            ..Motion::SETTLED
        }
    }

    fn view<'a>(&'a self, backdrop: &'a Backdrop, motion: &'a Motion) -> OverlayView<'a> {
        OverlayView {
            selection: &self.selection,
            bar: &self.bar,
            strip: self.strip.as_ref(),
            focus: self.focus,
            monitor: MONITOR,
            dim: 0.6,
            size_label: self.label.clone(),
            dark: true,
            accent: [0xd4, 0x78, 0x00, 0xff],
            motion,
            backdrop,
            transparency: true,
            exiting: self.exiting,
            markup: MarkupView {
                drawing: Some(DrawingView {
                    caption_frame: None,
                    doc: &self.doc,
                    in_progress: None,
                    hidden: None,
                    selected: None,
                    handle_scale: 1.0,
                    revision: self.revision,
                    dirty: self.dirty.as_ref().map(std::slice::from_ref),
                }),
                flyout: self.flyout.as_ref(),
                pinned_format: self.pinned_format.as_ref(),
                toast: None,
                scan_glow: None,
                notice: None,
                tooltip: self.tooltip.as_ref(),
                key_tips: None,
                magnifier: None,
                lens: self.lens,
                label_fade: self.label_fade,
                hint: self.hint.as_ref(),
                text: self.words.as_ref().map(|(words, lines, origin)| TextView {
                    words,
                    lines,
                    selected: self.selected,
                    hovered: self.hovered,
                    origin: *origin,
                    revision: self.text_revision,
                }),
                chips: Some(ChipsView {
                    chips: &self.chips,
                    hovered: None,
                    outline: self.outline,
                }),
                extractor: None,
                snap_guides: self.snap_guides,
                selection_on_marks: self.selection_on_marks,
            },
        }
    }
}

fn pen(points: &[(f32, f32)]) -> Object {
    Object::Stroke(Stroke {
        points: points
            .iter()
            .map(|&(x, y)| PointF { x, y })
            .collect::<Vec<_>>()
            .into(),
        color: Color {
            r: 0xe8,
            g: 0x11,
            b: 0x23,
            a: 0xff,
        },
        width: 4.0,
        highlighter: false,
    })
}

fn selected_rectangle(from: Point, to: Point) -> Frame {
    Frame::new(Mode::Rectangle, Vec::new()).pointer(&[
        Pointer::Down(from),
        Pointer::Move(to),
        Pointer::Up(to),
    ])
}

fn selected_with_a_drawing() -> Frame {
    selected_rectangle(at(200, 200), at(800, 600)).draw(pen(&[
        (250.5, 250.5),
        (500.5, 400.5),
        (700.5, 300.5),
    ]))
}

#[test]
fn a_stroke_added_repaints_only_its_area() {
    let scene = Scene::new();
    let before = selected_with_a_drawing();
    let after = before.clone().draw(pen(&[(300.5, 500.5), (340.5, 520.5)]));
    // Drawing edits live on `Layers::underlay` and never dirty `marks`.
    let changed = scene.underlay_only(&before, &after);
    assert!(
        covered(&changed) > 0 && covered(&changed) < 80 * 50,
        "{changed:?}"
    );
}

#[test]
fn a_drawing_stays_put_when_the_selection_shrinks_and_moves() {
    let scene = Scene::new();
    let before = selected_with_a_drawing();
    let mut after = before.clone();
    after.dirty = None;
    after.selection.on_pointer(Pointer::Down(at(800, 600)));
    after.selection.on_pointer(Pointer::Move(at(520, 420)));
    after.selection.on_pointer(Pointer::Up(at(520, 420)));
    scene.marks(&before, &after);
    scene.repaint(&before, &after, Layer::Underlay);
    let mut moved = after.clone();
    moved.selection.on_pointer(Pointer::Down(at(400, 300)));
    moved.selection.on_pointer(Pointer::Move(at(700, 330)));
    moved.selection.on_pointer(Pointer::Up(at(700, 330)));
    scene.marks(&after, &moved);
    scene.repaint(&after, &moved, Layer::Underlay);
}

#[test]
fn the_drawing_going_away_repaints_its_clip() {
    let scene = Scene::new();
    let before = selected_with_a_drawing();
    let mut after = before.clone();
    after.doc.undo();
    after.revision += 1;
    let changed = scene.underlay_only(&before, &after);
    assert!(covered(&changed) > 0, "{changed:?}");
}

#[test]
fn a_flyout_opening_repaints_only_around_it() {
    let before = selected_with_a_drawing();
    let mut after = before.clone();
    let anchor = rect(600, 610, 650, 660);
    after.flyout = Some(flyout(
        FlyoutKind::Pen,
        anchor,
        MONITOR,
        125,
        &default_style(),
    ));
    let changed = check(&before, &after);
    assert!(
        covered(&changed) < u64::from(W) * u64::from(H) / 3,
        "{changed:?}"
    );
}

#[test]
fn annotation_menu_keeps_both_rows_visible_and_animates_only_the_menu() {
    use snip_render::{
        Appearing, FLYOUT, FormatBar, RecordAction, TextTools, ToolbarKind, markup_toolbar,
        same_flyout,
    };
    let scene = Scene::new();
    let mut before = selected_with_a_drawing();
    let style = default_style();
    let bar = markup_toolbar(
        ToolbarKind::Overlay,
        125,
        snip_draw::Tool::Text,
        &style,
        true,
        true,
        TextTools::Off,
        RecordAction::Hidden,
    )
    .translate(220, 640);
    let strip = flyout(
        FlyoutKind::Caption(FormatBar::default()),
        bar.rect,
        MONITOR,
        125,
        &style,
    );
    let rows = [bar.rect, strip.rect, before.bar.rect];
    before.strip = Some(bar);
    before.flyout = Some(strip.clone());
    let p = at(600, 405);
    let mut menu = flyout(
        FlyoutKind::CaptionMenu {
            frame: false,
            selection: true,
            undo: true,
            redo: false,
            rotated: false,
            forward: false,
            backward: false,
        },
        rect(p.x, p.y, p.x + 1, p.y + 1),
        MONITOR,
        125,
        &style,
    );
    assert!(rows.iter().any(|r| r.intersect(&menu.rect).is_some()));
    menu.avoid_controls(p, MONITOR, &rows);
    assert!(rows.iter().all(|r| r.intersect(&menu.rect).is_none()));
    assert_eq!(menu.rect.intersect(&MONITOR), Some(menu.rect));
    let item = &menu.controls[0];
    assert_eq!(menu.hit(at(item.rect.left, item.rect.top)), Some(item.id));
    let mut open = before.clone();
    open.pinned_format = open.flyout.replace(menu.clone());
    scene.marks(&before, &open);
    scene.marks(&open, &before);
    for dark in [false, true] {
        let backdrop = Backdrop::new(0.6);
        let render = |f: &Frame| {
            scene.overlay(&OverlayView {
                dark,
                ..f.view(&backdrop, &Motion::SETTLED)
            })
        };
        let plain = render(&before);
        let shown = render(&open);
        for row in rows {
            for y in row.top..row.bottom {
                let start = 4 * (y as usize * W as usize + row.left as usize);
                let end = start + 4 * row.width() as usize;
                assert!(
                    plain.bgra[start..end] == shown.bgra[start..end],
                    "row changed at {y}"
                );
            }
        }
        assert!(plain.bgra != shown.bgra);
    }
    let now = Instant::now();
    for enabled in [false, true] {
        let mut motion = Appearing::new(FLYOUT, enabled, same_flyout);
        motion.show_at_once(&strip);
        motion.update_flyout(Some(&menu), now);
        assert!(motion.ghost(now).is_none());
        assert_eq!(motion.live(now).is_some(), enabled);
        let later = now + std::time::Duration::from_secs(1);
        motion.update_flyout(Some(&strip), later);
        assert!(motion.live(later).is_none());
        assert_eq!(
            motion.ghost(later).map(|(f, _)| f.kind),
            enabled.then_some(menu.kind)
        );
    }
}

#[test]
fn a_flyout_row_blending_and_its_knob_sliding_repaint_by_parts() {
    let mut before = selected_with_a_drawing();
    let anchor = rect(600, 610, 650, 660);
    let kind = FlyoutKind::Redact {
        emails: true,
        phones: false,
    };
    let f = flyout(kind, anchor, MONITOR, 125, &default_style());
    before.flyout = Some(f);
    let mut after = before.clone();
    // Halfway out of its hover, its knob halfway across.
    after.flyout_blends = vec![Blend {
        id: ControlId::RedactEmails,
        from: ControlState::Hovered,
        t: 0.5,
    }];
    after.knobs = vec![(
        ControlId::RedactEmails,
        snip_render::SwitchLook {
            on: 0.5,
            fill: 0.5,
            hover: 0.5,
            press: 0.0,
        },
    )];
    // Painted by parts as whole (the bars' areas, the flyout's among them), not whole.
    let changed = check(&before, &after);
    assert!(
        covered(&changed) < u64::from(W) * u64::from(H) / 3,
        "{changed:?}"
    );
}

#[test]
fn the_border_flash_repaints_only_along_the_edge() {
    let scene = Scene::new();
    let before = selected_with_a_drawing();
    let mut after = before.clone();
    after.dirty = None;
    after.flash = Some(0.6);
    let changed = scene.marks(&before, &after);
    // Bands just outside the 600 x 400 selection's edges, as deep as the glow reaches
    // (45 DIPs, 57 px at 125 %), not its inside.
    assert!(
        covered(&changed) < 2 * (600 + 400 + 2 * 60) * 60,
        "{changed:?}"
    );
    let mut gone = after.clone();
    gone.flash = None;
    scene.marks(&after, &gone);
}

#[test]
fn the_start_over_hint_repaints_only_around_itself() {
    let scene = Scene::new();
    let before = selected_with_a_drawing();
    let mut after = before.clone();
    after.dirty = None;
    after.hint = Some(hint_beside(
        START_OVER_HINT,
        0.0,
        at(1000, 650),
        MONITOR,
        100,
    ));
    let changed = scene.marks(&before, &after);
    assert!(covered(&changed) < 400 * 150, "{changed:?}");
    // Each step of its fade repaints only it too.
    let mut fading = after.clone();
    fading.hint_fade = Some(0.5);
    let changed = scene.marks(&after, &fading);
    assert!(covered(&changed) < 400 * 150, "{changed:?}");
}

/// The colour picker's bar with its value showing `ink` (alpha 0: none yet), as the
/// overlay sets the live colour under the pointer in place.
fn picker_with_live(ink: [u8; 4]) -> Frame {
    let mut f = Frame::new(Mode::Rectangle, Vec::new());
    f.bar = color_picker_bar(&monitor(), [0; 4], ColorFormat::Hex, true);
    let value = f
        .bar
        .ink
        .iter_mut()
        .find(|(id, _)| *id == ControlId::HexValue)
        .unwrap();
    value.1 = ink;
    f
}

#[test]
fn the_picker_bars_live_colour_repaints_only_its_value() {
    let scene = Scene::new();
    let none = picker_with_live([0; 4]);
    let red = picker_with_live([0x30, 0x3b, 0xff, 0xff]);
    let blue = picker_with_live([0xff, 0x80, 0x10, 0xff]);
    let value = none
        .bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::HexValue)
        .unwrap()
        .rect;
    // 4 DIPs of room at 125 %.
    let room = Rect {
        left: value.left - 5,
        top: value.top - 5,
        right: value.right + 5,
        bottom: value.bottom + 5,
    };
    for (before, after) in [(&none, &red), (&red, &blue)] {
        let changed = scene.marks(before, after);
        assert!(covered(&changed) > 0, "{changed:?}");
        for r in parts(&changed) {
            assert!(r.intersect(&room) == Some(*r), "{r:?} outside {room:?}");
        }
    }
}

/// The lens at `at`'s pixel, settled at x6, over the selection of `f`.
fn lens_at(f: &Frame, at: Point) -> LensView {
    let r = match f.selection.region() {
        Some(snip_geometry::Region::Rect(r)) => Some(*r),
        _ => None,
    };
    LensView {
        lens: lens(at, at, MONITOR, 100, LensZoom::X6.cell_px(100)),
        selection: r,
        dim: 0.6,
        opacity: 1.0,
    }
}

#[test]
fn the_lens_repaints_only_where_it_was_and_where_it_is() {
    let scene = Scene::new();
    let before = selected_with_a_drawing();
    let mut shown = before.clone();
    shown.dirty = None;
    shown.lens = Some(lens_at(&shown, at(800, 600)));
    let side = 160 + 2 * 32;
    let changed = scene.marks(&before, &shown);
    assert!(covered(&changed) < 2 * side * side, "{changed:?}");
    // It follows the corner, and the size label fades aside: only those repaint.
    let mut moved = shown.clone();
    moved.lens = Some(lens_at(&moved, at(805, 603)));
    moved.label_fade = Some(0.5);
    let changed = scene.marks(&shown, &moved);
    assert!(covered(&changed) < 3 * side * side, "{changed:?}");
}

/// Six lines of words, 30 px apart, read from the selection of [`selected_with_a_drawing`]
/// with its top-left at (200, 200).
fn with_words() -> Frame {
    let lines = (0..6)
        .map(|line| Line {
            words: (0..5)
                .map(|word| {
                    let left = 10.5 + word as f32 * 70.0;
                    let top = 20.25 + line as f32 * 30.0;
                    Word {
                        text: "word".into(),
                        height: None,
                        rect: snip_geometry::RectF {
                            left,
                            top,
                            right: left + 60.0,
                            bottom: top + 18.0,
                        },
                    }
                })
                .collect(),
        })
        .collect();
    let words = Recognised { lines };
    let lines = Arc::new(WordLines::of(&words));
    let mut f = selected_with_a_drawing();
    f.dirty = None;
    f.words = Some((Arc::new(words), lines, at(200, 200)));
    f
}

/// Lines `first` to `last` selected, whole.
fn select_lines(mut f: Frame, first: usize, last: usize) -> Frame {
    f.selected = Some((
        WordIndex {
            line: first,
            word: 0,
        },
        WordIndex {
            line: last,
            word: 4,
        },
    ));
    f.text_revision += 1;
    f
}

#[test]
fn a_selection_grown_by_a_line_repaints_only_that_line() {
    let scene = Scene::new();
    let before = select_lines(with_words(), 1, 2);
    let after = select_lines(before.clone(), 1, 3);
    let changed = scene.underlay_only(&before, &after);
    // Line 3 (the fourth) lies at y 310.25..328.25 and x 210.5..560.5 on the screen: only
    // it is repainted, with a few pixels round it.
    let band = Rect {
        left: 200,
        top: 300,
        right: 571,
        bottom: 339,
    };
    for r in parts(&changed) {
        assert!(r.intersect(&band) == Some(*r), "{r:?} outside {band:?}");
    }
    assert!(covered(&changed) > 0, "{changed:?}");
    // A word selected inside one line changes only that line too, and none selected all
    // that were.
    let mut one = after.clone();
    one.selected = Some((
        WordIndex { line: 4, word: 2 },
        WordIndex { line: 4, word: 2 },
    ));
    one.text_revision += 1;
    scene.underlay_only(&after, &one);
    let mut none = one.clone();
    none.selected = None;
    none.text_revision += 1;
    scene.underlay_only(&one, &none);
}

#[test]
fn new_words_repaint_where_they_show() {
    let scene = Scene::new();
    let before = select_lines(with_words(), 1, 2);
    let mut after = with_words();
    after.text_revision = before.text_revision + 1;
    let changed = scene.underlay_only(&before, &after);
    assert!(covered(&changed) > 0, "{changed:?}");
}

/// Scan text's highlights fading in, shown, and fading out once Scan text is off ([`TIP`]):
/// each frame repaints round the words only on `Layers::underlay`, never the whole selection
/// and never `marks`, and comes out as painted whole.
///
/// [`TIP`]: snip_render::TIP
#[test]
fn highlights_fading_in_and_out_repaint_only_round_their_words() {
    let scene = Scene::new();
    let shown = select_lines(with_words(), 1, 1);
    let mut none = shown.clone();
    none.words = None;
    let fade_in = |o: f32| Frame {
        words_fade: Some(o),
        ..shown.clone()
    };
    let (words, lines, origin) = shown.words.clone().unwrap();
    let ghost = Arc::new(Highlights {
        words,
        lines,
        selected: shown.selected,
        hovered: shown.hovered,
        origin,
    });
    let fade_out = |o: f32| Frame {
        words_ghost: Some((Arc::clone(&ghost), o)),
        ..none.clone()
    };
    // The words lie at 210.5..560.5 x 220.25..388.25 on the screen.
    let round = Rect {
        left: 200,
        top: 210,
        right: 571,
        bottom: 399,
    };
    let frames = [
        none.clone(),
        fade_in(0.0),
        fade_in(0.4),
        shown.clone(),
        fade_out(0.7),
        fade_out(0.2),
        none.clone(),
    ];
    for pair in frames.windows(2) {
        let changed = scene.underlay_only(&pair[0], &pair[1]);
        assert!(covered(&changed) > 0, "{changed:?}");
        for r in parts(&changed) {
            assert!(r.intersect(&round) == Some(*r), "{r:?} outside {round:?}");
        }
    }
}

#[test]
fn hovering_a_word_repaints_only_the_affected_line() {
    let scene = Scene::new();
    let base = with_words();
    let mut hover_line_0 = base.clone();
    hover_line_0.hovered = Some(WordIndex { line: 0, word: 0 });
    hover_line_0.text_revision = 1;
    let mut hover_line_2 = base.clone();
    hover_line_2.hovered = Some(WordIndex { line: 2, word: 0 });
    hover_line_2.text_revision = 2;

    let first = scene.underlay_only(&base, &hover_line_0);
    assert_eq!(parts(&first).len(), 1, "{first:?}");
    let moved = scene.underlay_only(&hover_line_0, &hover_line_2);
    assert_eq!(parts(&moved).len(), 2, "{moved:?}");
    let left = scene.underlay_only(&hover_line_2, &base);
    assert_eq!(parts(&left).len(), 1, "{left:?}");
}

/// The QR chips fading in and out as a toast or a tooltip does ([`TIP`]): each frame
/// repaints the chips only, and comes out as painted whole.
///
/// [`TIP`]: snip_render::TIP
#[test]
fn chips_fading_in_and_out_repaint_only_round_them() {
    let scene = Scene::new();
    let mut none = selected_with_a_drawing();
    none.dirty = None;
    let chip = qr_chip(
        Rect {
            left: 300,
            top: 300,
            right: 400,
            bottom: 400,
        },
        MONITOR,
        125,
        "https://example.com".to_owned(),
        snip_text::QrKind::Link,
        0,
    );
    let mut shown = none.clone();
    shown.chips = vec![chip.clone()];
    let fade_in = |o: f32| Frame {
        chips_fade: vec![(chip.copy.id, o)],
        ..shown.clone()
    };
    let ghost = Arc::new(chip.clone());
    let fade_out = |o: f32| Frame {
        chips_ghost: vec![(Arc::clone(&ghost), o)],
        ..none.clone()
    };
    // The chip and its shadow (48 DIPs at 125 %), no more.
    let round = Rect {
        left: chip.rect.left - 60,
        top: chip.rect.top - 60,
        right: chip.rect.right + 60,
        bottom: chip.rect.bottom + 60,
    };
    let frames = [
        none.clone(),
        fade_in(0.0),
        fade_in(0.5),
        shown.clone(),
        fade_out(0.6),
        none.clone(),
    ];
    for pair in frames.windows(2) {
        let changed = scene.marks(&pair[0], &pair[1]);
        assert!(covered(&changed) > 0, "{changed:?}");
        for r in parts(&changed) {
            assert!(r.intersect(&round) == Some(*r), "{r:?} outside {round:?}");
        }
    }
}

#[test]
fn a_returning_chip_does_not_repaint_its_neighbour() {
    let scene = Scene::new();
    let mut frame = selected_with_a_drawing();
    frame.dirty = None;
    for (i, x) in [(0, 150), (1, 960)] {
        frame.chips.push(qr_chip(
            rect(x, 300, x + 80, 380),
            MONITOR,
            125,
            format!("code {i}"),
            snip_text::QrKind::Text,
            i,
        ));
    }
    let mut fading = frame.clone();
    fading.chips_fade.push((ControlId::QrCopy(0), 0.5));
    let changed = scene.marks(&fading, &frame);
    assert!(covered(&changed) > 0);
    for r in parts(&changed) {
        assert!(r.intersect(&frame.chips[1].rect).is_none(), "{changed:?}");
    }
}

fn at(x: i32, y: i32) -> Point {
    Point { x, y }
}

/// Compare the full frame exactly. Locate bad pixels only on a mismatch.
#[track_caller]
fn same_pixels(actual: &Bitmap, whole: &Bitmap, context: impl std::fmt::Debug) {
    assert_eq!(actual.size, MONITOR.size());
    assert_eq!(whole.size, MONITOR.size());
    assert_eq!(actual.bgra.len(), (W * H * 4) as usize);
    assert_eq!(whole.bgra.len(), actual.bgra.len());
    if actual.bgra == whole.bgra {
        return;
    }
    let mut wrong = (0..H)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .filter(|&(x, y)| actual.pixel(x, y) != whole.pixel(x, y));
    let first = wrong.next().unwrap();
    let count = 1 + wrong.count();
    let worst = actual
        .bgra
        .iter()
        .zip(&whole.bgra)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    panic!("{context:?}: {count} pixels differ, first at {first:?}, largest channel error {worst}");
}

#[derive(Clone, Copy, Debug)]
enum Layer {
    Marks,
    Underlay,
}

/// Reuse the software device and frozen picture within a sequence. Each comparison
/// still gets its own backdrop and two fresh targets.
struct Scene {
    image: snip_render::Image,
    renderer: Renderer,
}

impl Scene {
    fn new() -> Self {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let image = renderer.image(&pattern()).unwrap();
        Self { image, renderer }
    }

    fn frame(
        &self,
        frame: &Frame,
        backdrop: &Backdrop,
        paint: fn(&mut snip_render::Painter<'_>, &snip_render::Image, &OverlayView<'_>),
    ) -> Bitmap {
        let motion = frame.motion();
        let view = frame.view(backdrop, &motion);
        paint_offscreen(&self.renderer, MONITOR.size(), |p| {
            paint(p, &self.image, &view)
        })
    }

    fn overlay(&self, view: &OverlayView<'_>) -> Bitmap {
        paint_offscreen(&self.renderer, MONITOR.size(), |p| {
            paint_overlay(p, &self.image, view)
        })
    }

    /// The dim-only background under a separately composited selection line.
    fn line_background(&self, view: &OverlayView<'_>) -> Bitmap {
        self.overlay(&OverlayView {
            exiting: true,
            motion: &Motion {
                bar_away: true,
                ..Motion::SETTLED
            },
            size_label: None,
            markup: MarkupView::default(),
            ..*view
        })
    }

    #[track_caller]
    fn marks(&self, before: &Frame, after: &Frame) -> Changed {
        self.repaint_labeled("", before, after, Layer::Marks)
    }

    #[track_caller]
    fn marks_for(&self, row: &str, before: &Frame, after: &Frame) -> Changed {
        self.repaint_labeled(row, before, after, Layer::Marks)
    }

    #[track_caller]
    fn underlay_only(&self, before: &Frame, after: &Frame) -> Changed {
        assert_eq!(self.marks(before, after), Changed::Parts(Vec::new()));
        self.repaint_labeled("", before, after, Layer::Underlay)
    }

    #[track_caller]
    fn repaint(&self, before: &Frame, after: &Frame, layer: Layer) -> Changed {
        self.repaint_labeled("", before, after, layer)
    }

    /// Update just the changed parts and compare with a complete paint on a separate target.
    #[track_caller]
    fn repaint_labeled(&self, row: &str, before: &Frame, after: &Frame, layer: Layer) -> Changed {
        let backdrop = Backdrop::new(0.6);
        let before_m = before.motion();
        let after_m = after.motion();
        let before = before.view(&backdrop, &before_m);
        let after = after.view(&backdrop, &after_m);
        let paint = match layer {
            Layer::Marks => paint_marks,
            Layer::Underlay => paint_underlay,
        };

        let mut t = self.renderer.offscreen(MONITOR.size()).unwrap();
        let mut p = t.begin().unwrap();
        paint(&mut p, &self.image, &before);
        p.finish().unwrap();
        let changed = match layer {
            Layer::Marks => changed_parts(Some(&footprint(&before)), &footprint(&after)),
            Layer::Underlay => underlay_changed_parts(
                Some(&underlay_footprint(&before)),
                &underlay_footprint(&after),
            ),
        };
        let mut p = t.begin().unwrap();
        match (layer, &changed) {
            (_, Changed::Whole) => paint(&mut p, &self.image, &after),
            (Layer::Marks, Changed::Parts(parts)) => {
                paint_marks_parts(&mut p, &self.image, &after, parts)
            }
            (Layer::Underlay, Changed::Parts(parts)) => {
                paint_underlay_parts(&mut p, &self.image, &after, parts)
            }
        }
        p.finish().unwrap();
        let partial = t.read_back().unwrap();

        let mut fresh = self.renderer.offscreen(MONITOR.size()).unwrap();
        let mut p = fresh.begin().unwrap();
        paint(&mut p, &self.image, &after);
        p.finish().unwrap();
        same_pixels(
            &partial,
            &fresh.read_back().unwrap(),
            (row, layer, &changed),
        );
        changed
    }
}

#[track_caller]
fn check(before: &Frame, after: &Frame) -> Changed {
    Scene::new().marks(before, after)
}

fn parts(changed: &Changed) -> &[Rect] {
    match changed {
        Changed::Parts(p) => p,
        Changed::Whole => panic!("the whole frame was painted"),
    }
}

fn covered(changed: &Changed) -> u64 {
    parts(changed)
        .iter()
        .map(|r| u64::from(r.width()) * u64::from(r.height()))
        .sum()
}

#[test]
fn a_qr_codes_outline_repaints_only_around_the_code() {
    let scene = Scene::new();
    // Hovering a chip outlines its code in the picture.
    let mut before = selected_with_a_drawing();
    before.dirty = None;
    let code = rect(300, 300, 400, 400);
    before.chips = vec![qr_chip(
        code,
        MONITOR,
        125,
        "https://example.com".to_owned(),
        snip_text::QrKind::Link,
        0,
    )];
    let mut after = before.clone();
    after.outline = Some(code);
    let changed = scene.marks(&before, &after);
    assert!(covered(&changed) < 120 * 120, "{changed:?}");
    scene.marks(&after, &before);
}

#[test]
fn a_rectangle_being_dragged_repaints_only_around_its_edges() {
    let start = Frame::new(Mode::Rectangle, Vec::new());
    let before = start
        .clone()
        .pointer(&[Pointer::Down(at(200, 300)), Pointer::Move(at(700, 650))]);
    let after = start.pointer(&[Pointer::Down(at(200, 300)), Pointer::Move(at(712, 661))]);
    let changed = check(&before, &after);
    // Bands along the edges and the label, far less than the selection's 500 x 350.
    assert!(covered(&changed) < 500 * 350 / 2, "{changed:?}");
}

#[test]
fn selected_rectangle_resized_or_moved_repaints_by_parts() {
    let scene = Scene::new();
    let cases = [
        (
            "resized by corner",
            at(200, 300),
            at(700, 650),
            at(700, 650),
            at(690, 640),
        ),
        (
            "moved far",
            at(100, 300),
            at(300, 450),
            at(200, 400),
            at(900, 500),
        ),
    ];
    for (row, a, b, down, to) in cases {
        let before = selected_rectangle(a, b);
        let after = before
            .clone()
            .pointer(&[Pointer::Down(down), Pointer::Move(to)]);
        scene.marks_for(row, &before, &after);
    }
}

/// Thin bands along the edges (including the 14-DIP outer cutout lift shadow), the label
/// and the handles: a small share of the monitor.
fn assert_thin(changed: &Changed) {
    let monitor = u64::from(W) * u64::from(H);
    assert!(covered(changed) < monitor / 6, "{changed:?}");
}

#[test]
fn resizing_a_large_selection_by_a_corner_or_edge_repaints_thin_bands() {
    let scene = Scene::new();
    // Its label sits inside the top-left corner, under the capture bar.
    let before = selected_rectangle(at(40, 20), at(1240, 780));
    let resize = |from, to| {
        let after = before
            .clone()
            .pointer(&[Pointer::Down(from), Pointer::Move(to)]);
        assert_thin(&scene.marks(&before, &after));
    };
    resize(at(1240, 780), at(1231, 773));
    resize(at(40, 400), at(52, 400));
    resize(at(640, 20), at(640, 26));
}

#[test]
fn a_large_selection_moved_in_steps_stays_exact() {
    let scene = Scene::new();
    // Moving a large selection repaints thin bands, not its inside, both for a small single
    // step forward and several steps in a row painted over one another.
    let mut frame = Frame::new(Mode::Rectangle, Vec::new()).pointer(&[
        Pointer::Down(at(60, 30)),
        Pointer::Move(at(1180, 740)),
        Pointer::Up(at(1180, 740)),
        Pointer::Down(at(600, 400)),
    ]);
    let steps = [
        at(611, 406),
        at(602, 401),
        at(593, 396),
        at(584, 391),
        at(575, 386),
    ];
    for to in steps {
        let next = frame.clone().pointer(&[Pointer::Move(to)]);
        assert_thin(&scene.marks(&frame, &next));
        frame = next;
    }
}

#[test]
fn dragged_selection_near_bar_or_top_edge_repaints_by_parts() {
    let scene = Scene::new();
    let cases = [
        // The capture bar sits at the top middle; the selection's hole shows through it.
        ("under capture bar", at(400, 0), at(600, 30), at(660, 45)),
        // Dragged up to the monitor's top: the label goes inside the selection.
        (
            "label moves inside at top edge",
            at(900, 200),
            at(1100, 400),
            at(1100, 2),
        ),
    ];
    for (row, down, mid, to) in cases {
        let start = Frame::new(Mode::Rectangle, Vec::new());
        let before = start
            .clone()
            .pointer(&[Pointer::Down(down), Pointer::Move(mid)]);
        let after = start.pointer(&[Pointer::Down(down), Pointer::Move(to)]);
        scene.marks_for(row, &before, &after);
    }
}

#[test]
fn window_mode_moving_between_windows() {
    let windows = vec![
        WindowInfo {
            id: 1,
            bounds: Rect {
                left: 100,
                top: 200,
                right: 600,
                bottom: 700,
            },
            title: String::new(),
        },
        WindowInfo {
            id: 2,
            bounds: Rect {
                left: 500,
                top: 150,
                right: 1200,
                bottom: 600,
            },
            title: String::new(),
        },
    ];
    let start = Frame::new(Mode::Window, windows);
    let before = start.clone().pointer(&[Pointer::Move(at(200, 650))]);
    let after = start.pointer(&[Pointer::Move(at(1000, 300))]);
    let changed = check(&before, &after);
    // The dim moves with the compositor's bands: only the outlines' strips (and the bar's
    // acrylic, over the hole) are repainted.
    assert!(covered(&changed) < u64::from(W * H) / 4, "{changed:?}");
}

#[test]
fn window_mode_from_a_small_window_to_one_over_the_whole_monitor() {
    let scene = Scene::new();
    // What made the whole 4K monitor repaint before the dim was the compositor's: a
    // highlight going from a small window to a full-screen one, and back.
    let windows = vec![
        WindowInfo {
            id: 1,
            bounds: Rect {
                left: 500,
                top: 300,
                right: 700,
                bottom: 450,
            },
            title: String::new(),
        },
        WindowInfo {
            id: 2,
            bounds: MONITOR,
            title: String::new(),
        },
    ];
    let start = Frame::new(Mode::Window, windows);
    let small = start.clone().pointer(&[Pointer::Move(at(600, 400))]);
    let whole = start.pointer(&[Pointer::Move(at(100, 700))]);
    for (before, after) in [(&small, &whole), (&whole, &small)] {
        let changed = scene.marks(before, after);
        assert!(covered(&changed) < u64::from(W * H) / 4, "{changed:?}");
    }
}

#[test]
fn a_freeform_shape_selected_paints_its_dim_whole() {
    // Drawn, the compositor dims everything; selected, its dim is painted into the marks
    // layer, every pixel of which changes.
    let start = Frame::new(Mode::Freeform, Vec::new());
    let mut events = vec![Pointer::Down(at(300, 300))];
    for p in [at(600, 280), at(700, 500), at(400, 600), at(280, 450)] {
        events.push(Pointer::Move(p));
    }
    let drawing = start.pointer(&events);
    let selected = drawing.clone().pointer(&[Pointer::Up(at(280, 450))]);
    assert!(matches!(
        selected.selection.region(),
        Some(snip_geometry::Region::Path(_))
    ));
    assert_eq!(check(&drawing, &selected), Changed::Whole);
}

/// A pentagram, selected, with a stroke drawn through it: by the even-odd rule its five
/// points are inside the shape and its middle is not.
fn selected_star() -> Frame {
    let corners = [
        at(640, 150),
        at(840, 700),
        at(300, 360),
        at(980, 360),
        at(440, 700),
    ];
    let mut events = vec![Pointer::Down(corners[0])];
    events.extend(corners[1..].iter().map(|c| Pointer::Move(*c)));
    events.push(Pointer::Up(corners[4]));
    let star = Frame::new(Mode::Freeform, Vec::new()).pointer(&events);
    assert!(matches!(
        star.selection.region(),
        Some(snip_geometry::Region::Path(_))
    ));
    star.draw(pen(&[(640.5, 250.5), (640.5, 520.5), (560.5, 560.5)]))
}

/// Paints `frame` whole with `motion`, then each of `parts` again on its own over that,
/// and checks that no pixel changed: a part comes out as the whole frame paints it.
fn parts_repaint_as_the_whole(frame: &Frame, motion: &Motion, parts: &[Rect]) {
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let backdrop = Backdrop::new(0.6);
    let mut t = r.offscreen(Size { w: W, h: H }).unwrap();
    let mut p = t.begin().unwrap();
    paint_marks(&mut p, &image, &frame.view(&backdrop, motion));
    p.finish().unwrap();
    let whole = t.read_back().unwrap();
    let mut p = t.begin().unwrap();
    paint_marks_parts(&mut p, &image, &frame.view(&backdrop, motion), parts);
    p.finish().unwrap();
    let again = t.read_back().unwrap();
    same_pixels(&again, &whole, parts);
}

#[test]
fn parts_clear_of_a_freeform_outline_repaint_as_the_whole_frame() {
    // A part the outline stays clear of is painted without the shape's polygon: the dim as
    // a rectangle or not at all, by the side it lies on.
    let parts = [
        // Inside the star's top point, on the stroke: lit.
        rect(620, 290, 660, 330),
        // In its middle, outside by the even-odd rule: the stroke under the dim.
        rect(600, 420, 680, 500),
        // Just past where the outline's shadow ends, below the edge at y = 360.
        rect(600, 382, 680, 400),
        // Outside the shape's bounds, and under the capture bar.
        rect(20, 300, 120, 380),
        rect(500, 0, 780, 90),
        // Across the outline, and close beside it: painted with the polygon, as before.
        rect(560, 340, 720, 380),
        rect(600, 364, 680, 376),
    ];
    let star = selected_star();
    parts_repaint_as_the_whole(&star, &star.motion(), &parts);
    // Just closed: the closing stretch half drawn, the inside still lighting up.
    let closing = Motion {
        marks: snip_render::SelectionMotion {
            closing: Some((0.5, 0.4)),
            ..snip_render::SelectionMotion::SETTLED
        },
        ..star.motion()
    };
    parts_repaint_as_the_whole(&star, &closing, &parts);
    // The outline's pulse reaches further than its marks.
    let mut flashing = star.clone();
    flashing.flash = Some(0.6);
    parts_repaint_as_the_whole(&flashing, &flashing.motion(), &parts);
}

fn check_freeform_end(mut events: Vec<Pointer>, to: Point) -> Changed {
    let start = Frame::new(Mode::Freeform, Vec::new());
    let before = start.clone().pointer(&events);
    events.push(Pointer::Move(to));
    check(&before, &start.pointer(&events))
}

#[test]
fn a_freeform_shape_being_drawn_repaints_its_new_end() {
    let mut events = vec![Pointer::Down(at(300, 300))];
    for i in 1..40 {
        events.push(Pointer::Move(at(300 + i * 12, 300 + (i * i) % 200)));
    }
    let changed = check_freeform_end(events, at(800, 420));
    assert!(covered(&changed) < 200 * 200, "{changed:?}");
}

/// A figure eight drawn point by point: the line crosses its own earlier stretches.
fn figure_eight(n: usize) -> Vec<Pointer> {
    let mut events = vec![Pointer::Down(at(640, 400))];
    for i in 1..n {
        let t = i as f64 * 0.035;
        let x = 640.0 + 330.0 * t.sin();
        let y = 400.0 + 220.0 * (2.0 * t).sin();
        events.push(Pointer::Move(at(x.round() as i32, y.round() as i32)));
    }
    events
}

#[test]
fn a_long_freeform_shape_repaints_only_its_new_end_exactly() {
    // Some 1700 pixels of line, crossed once: the new end's stretch is stroked on its own,
    // its dashes going on from the line's length so far.
    let events = figure_eight(170);
    let last = match events.last() {
        Some(Pointer::Move(p)) => *p,
        _ => unreachable!(),
    };
    let changed = check_freeform_end(events, at(last.x - 7, last.y + 9));
    assert!(covered(&changed) < 60 * 60, "{changed:?}");
}

#[test]
fn a_freeform_end_across_the_line_repaints_exactly() {
    // The new end crosses the start of the line: both stretches lie in its part.
    let events = figure_eight(170);
    check_freeform_end(events, at(655, 406));
}

#[test]
fn a_freeform_shape_drawn_frame_by_frame_ends_as_painted_whole() {
    // Every frame paints only its parts over the last one, as the overlay does while the
    // shape is drawn; after the whole stroke, the picture is the one painted at once.
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let backdrop = Backdrop::new(0.6);
    let size = Size { w: W, h: H };
    let events = figure_eight(260);
    let mut frame = Frame::new(Mode::Freeform, Vec::new()).pointer(&events[..2]);
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    let m0 = frame.motion();
    paint_marks(&mut p, &image, &frame.view(&backdrop, &m0));
    p.finish().unwrap();
    for chunk in events[2..].chunks(3) {
        let m_prev = frame.motion();
        let shown = footprint(&frame.view(&backdrop, &m_prev));
        frame = frame.pointer(chunk);
        let m_now = frame.motion();
        let changed = changed_parts(Some(&shown), &footprint(&frame.view(&backdrop, &m_now)));
        let Changed::Parts(ps) = &changed else {
            panic!("a whole frame while drawing");
        };
        let mut p = t.begin().unwrap();
        paint_marks_parts(&mut p, &image, &frame.view(&backdrop, &m_now), ps);
        p.finish().unwrap();
    }
    let partial = t.read_back().unwrap();
    let mut fresh = r.offscreen(size).unwrap();
    let mut p = fresh.begin().unwrap();
    let m_end = frame.motion();
    paint_marks(&mut p, &image, &frame.view(&backdrop, &m_end));
    p.finish().unwrap();
    let whole = fresh.read_back().unwrap();
    same_pixels(&partial, &whole, "freeform frame by frame");
}

#[test]
fn hovering_a_button_repaints_the_bar_only() {
    let before = Frame::new(Mode::Rectangle, Vec::new());
    let mut after = before.clone();
    let button = after.bar.controls[2].rect;
    after.bar.hover(Some(at(
        (button.left + button.right) / 2,
        (button.top + button.bottom) / 2,
    )));
    assert_ne!(after.bar, before.bar);
    let changed = check(&before, &after);
    let bar = after.bar.rect;
    assert!(
        parts(&changed)
            .iter()
            .all(|p| p.intersect(&bar).is_some() && p.width() < W / 2),
        "{changed:?}"
    );
}

#[test]
fn opening_the_menu_and_moving_the_focus() {
    let before = Frame::new(Mode::Rectangle, Vec::new());
    let mut after = before.clone();
    after.bar.menu.open = true;
    after.focus = Some(ControlId::ModeMenu);
    check(&before, &after);
}

#[test]
fn the_strip_appearing_beside_a_selection() {
    let selected = selected_rectangle(at(200, 300), at(700, 650));
    let mut after = selected.clone();
    after.strip = Some(selection_strip(
        &monitor(),
        Rect {
            left: 200,
            top: 300,
            right: 701,
            bottom: 651,
        },
    ));
    check(&selected, &after);
}

#[test]
fn a_tooltip_replaced_by_the_next_buttons_repaints_where_it_was() {
    // A's pixels must not stay on screen beside B's.
    let mut a = selected_rectangle(at(200, 300), at(700, 650));
    let strip = selection_strip(
        &monitor(),
        Rect {
            left: 200,
            top: 300,
            right: 701,
            bottom: 651,
        },
    );
    a.tooltip = tooltip_for(&strip, ControlId::Copy, MONITOR);
    a.strip = Some(strip);
    let mut b = a.clone();
    b.tooltip = tooltip_for(b.strip.as_ref().unwrap(), ControlId::Save, MONITOR);
    let old = a.tooltip.as_ref().unwrap().rect;
    assert_ne!(Some(old), b.tooltip.as_ref().map(|t| t.rect));
    let changed = check(&a, &b);
    let parts = parts(&changed);
    for y in old.top..old.bottom {
        for x in old.left..old.right {
            assert!(
                parts.iter().any(|r| r.contains(at(x, y))),
                "{x},{y} of A's tooltip {old:?} is not repainted: {parts:?}"
            );
        }
    }
}

#[test]
fn nothing_changed_paints_nothing() {
    let frame = Frame::new(Mode::Rectangle, Vec::new())
        .pointer(&[Pointer::Down(at(200, 300)), Pointer::Move(at(700, 650))]);
    assert_eq!(check(&frame, &frame), Changed::Parts(Vec::new()));
}

#[test]
fn a_new_dim_or_no_earlier_frame_paints_everything() {
    let frame = Frame::new(Mode::Rectangle, Vec::new());
    let backdrop = Backdrop::new(0.6);
    let m = frame.motion();
    let now = footprint(&frame.view(&backdrop, &m));
    assert_eq!(changed_parts(None, &now), Changed::Whole);
    // With DComp handling the rectangular dim bands (`painted_dim == false`), a dim fade
    // dirties only the marks-layer panels/shadows that depend on dim, not the whole monitor.
    let mut dimmer = frame.view(&backdrop, &m);
    dimmer.dim = 0.3;
    let dim_change = changed_parts(Some(&footprint(&dimmer)), &now);
    let Changed::Parts(dim_parts) = dim_change else {
        panic!("expected partial dirty rects on DComp dim fade, got {dim_change:?}");
    };
    assert!(!dim_parts.is_empty());
    assert!(
        dim_parts
            .iter()
            .all(|p| p.intersect(&frame.bar.rect).is_some()),
        "only the acrylic capture bar should dirty on a no-selection dim fade: {dim_parts:?}"
    );
    // With a selected freeform shape (`painted_dim == true`), dim is painted into the marks
    // layer so changing dim still repaints the whole monitor.
    let freeform = Frame::new(Mode::Freeform, Vec::new()).pointer(&[
        Pointer::Down(at(300, 300)),
        Pointer::Move(at(600, 280)),
        Pointer::Move(at(700, 500)),
        Pointer::Move(at(400, 600)),
        Pointer::Up(at(280, 450)),
    ]);
    let fm = freeform.motion();
    let freeform_now = footprint(&freeform.view(&backdrop, &fm));
    let mut freeform_dimmer = freeform.view(&backdrop, &fm);
    freeform_dimmer.dim = 0.3;
    assert_eq!(
        changed_parts(Some(&footprint(&freeform_dimmer)), &freeform_now),
        Changed::Whole
    );
}

#[test]
fn the_exit_starts_with_a_whole_frame() {
    // The bars and marks go at once when the overlay starts closing, even before the dim
    // has moved.
    let frame = Frame::new(Mode::Rectangle, Vec::new())
        .pointer(&[Pointer::Down(at(200, 300)), Pointer::Move(at(700, 650))]);
    let backdrop = Backdrop::new(0.6);
    let m = frame.motion();
    let open = footprint(&frame.view(&backdrop, &m));
    let mut closing = frame.view(&backdrop, &m);
    closing.exiting = true;
    assert_eq!(
        changed_parts(Some(&open), &footprint(&closing)),
        Changed::Whole
    );
}

#[cfg(feature = "manual-benches")]
fn drag_view<'a>(
    f: &'a (Selection, Option<String>),
    bar: &'a Bar,
    backdrop: &'a Backdrop,
    monitor: Rect,
) -> OverlayView<'a> {
    OverlayView {
        selection: &f.0,
        bar,
        strip: None,
        focus: None,
        monitor,
        dim: 0.6,
        size_label: f.1.clone(),
        dark: true,
        accent: [0xd4, 0x78, 0x00, 0xff],
        motion: Motion::settled(),
        backdrop,
        transparency: true,
        exiting: false,
        markup: MarkupView::default(),
    }
}

/// One drag at 4K, 150 %: the frames' selections and size labels.
#[cfg(feature = "manual-benches")]
fn drag_frames(scenario: &str, layout: &Layout) -> Vec<(Selection, Option<String>)> {
    let mut selection = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 12);
    let label = |s: &Selection| {
        s.region()
            .and_then(|r| match r {
                snip_geometry::Region::Rect(r) => Some(*r),
                snip_geometry::Region::Path(_) => None,
            })
            .or_else(|| s.dragging_rect())
            .map(|r| format!("{} x {}", r.width(), r.height()))
    };
    let select = |s: &mut Selection, a: Point, b: Point| {
        s.on_pointer(Pointer::Down(a));
        s.on_pointer(Pointer::Move(b));
        s.on_pointer(Pointer::Up(b));
    };
    // Each frame moves the pointer by a few pixels, as at 240 Hz.
    let (start, step): (Point, (i32, i32)) = match scenario {
        "new drag" => {
            selection.on_pointer(Pointer::Down(at(800, 600)));
            (at(2400, 1500), (7, 5))
        }
        "resize corner" => {
            select(&mut selection, at(300, 200), at(3500, 1950));
            (at(3499, 1949), (-6, -4))
        }
        "resize edge" => {
            select(&mut selection, at(300, 200), at(3500, 1950));
            (at(3499, 1000), (-6, 0))
        }
        "resize under bar" => {
            select(&mut selection, at(300, 40), at(3500, 1950));
            (at(1900, 40), (0, 3))
        }
        "move" => {
            select(&mut selection, at(300, 200), at(3400, 1900));
            (at(1800, 1000), (-6, -4))
        }
        _ => panic!("{scenario}"),
    };
    if scenario != "new drag" {
        selection.on_pointer(Pointer::Down(start));
    }
    (0..51)
        .map(|i| {
            selection.on_pointer(Pointer::Move(at(
                start.x + i * step.0,
                start.y + i * step.1,
            )));
            let l = label(&selection);
            (selection.clone(), l)
        })
        .collect()
}

#[cfg(feature = "manual-benches")]
fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// Provisional timing: 50 pointer moves
/// of drags at 4K, painted whole and by parts, on the software renderer and the graphics
/// card. Each run of 50 frames ends with one read-back, so the card has finished; the
/// read-back's own time is taken off. Select `--features manual-benches` and
/// pass `--ignored --nocapture` to the test binary.
#[cfg(feature = "manual-benches")]
#[test]
#[ignore = "timing only: prints numbers"]
fn time_a_pointer_move_whole_and_by_parts() {
    let (w, h) = (3840u32, 2160u32);
    let mon = Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        },
        scale_percent: 150,
        hdr: false,
    };
    let layout = Layout::new(vec![mon.clone()]).unwrap();
    let bar = capture_bar(&mon, Mode::Rectangle, true, false, false, false);
    for backend in [Backend::Software, Backend::Hardware] {
        let r = Renderer::new(backend).unwrap();
        let mut picture = Bitmap::new(Size { w, h });
        picture.bgra.fill(0x80);
        let image = r.image(&picture).unwrap();
        let backdrop = Backdrop::new(0.6);
        let mut target = r.offscreen(Size { w, h }).unwrap();
        for scenario in [
            "new drag",
            "resize corner",
            "resize edge",
            "resize under bar",
            "move",
        ] {
            let frames = drag_frames(scenario, &layout);
            let view = |f| drag_view(f, &bar, &backdrop, mon.bounds);
            let parts: Vec<Changed> = frames
                .windows(2)
                .map(|pair| {
                    changed_parts(
                        Some(&footprint(&view(&pair[0]))),
                        &footprint(&view(&pair[1])),
                    )
                })
                .collect();
            let mut run = |by_parts: bool| {
                // Warm up, then time.
                let mut p = target.begin().unwrap();
                paint_marks(&mut p, &image, &view(&frames[0]));
                p.finish().unwrap();
                let _ = target.read_back().unwrap();
                let mut cpu = Vec::new();
                let t = Instant::now();
                for (f, changed) in frames[1..].iter().zip(&parts) {
                    let c = Instant::now();
                    let mut p = target.begin().unwrap();
                    match (by_parts, changed) {
                        (true, Changed::Parts(ps)) => {
                            paint_marks_parts(&mut p, &image, &view(f), ps);
                        }
                        _ => paint_marks(&mut p, &image, &view(f)),
                    }
                    p.finish().unwrap();
                    cpu.push(c.elapsed().as_secs_f64() * 1000.0);
                }
                let _ = target.read_back().unwrap();
                let total = t.elapsed().as_secs_f64() * 1000.0;
                (total, percentile(&mut cpu, 0.5), percentile(&mut cpu, 0.95))
            };
            let whole = run(false);
            let by_parts = run(true);
            let t = Instant::now();
            let _ = target.read_back().unwrap();
            let readback = t.elapsed().as_secs_f64() * 1000.0;
            let mut dirty: Vec<f64> = parts
                .iter()
                .map(|c| match c {
                    Changed::Parts(ps) => ps
                        .iter()
                        .map(|r| u64::from(r.width()) * u64::from(r.height()))
                        .sum::<u64>() as f64,
                    Changed::Whole => f64::from(w * h),
                })
                .collect();
            let count = parts
                .iter()
                .map(|c| match c {
                    Changed::Parts(ps) => ps.len(),
                    Changed::Whole => 1,
                })
                .max()
                .unwrap_or(0);
            println!(
                "{backend:?} {scenario}: per frame whole {:.3} ms (cpu p50 {:.3} p95 {:.3}), by parts {:.3} ms (cpu p50 {:.3} p95 {:.3}); dirty p95 {:.0} px ({:.2} %), at most {count} parts",
                (whole.0 - readback) / 50.0,
                whole.1,
                whole.2,
                (by_parts.0 - readback) / 50.0,
                by_parts.1,
                by_parts.2,
                percentile(&mut dirty, 0.95),
                percentile(&mut dirty, 0.95) * 100.0 / f64::from(w * h),
            );
        }
    }
}

#[test]
fn magnetic_snap_guides_and_lock_pulse_paint_identically_by_parts() {
    let scene = Scene::new();
    use snip_render::SnapGuides;

    // 1. Fresh drag (!handles): snapping, pulsing down, and releasing match full repaints.
    let dragging = Frame::new(Mode::Rectangle, Vec::new())
        .pointer(&[Pointer::Down(at(200, 180)), Pointer::Move(at(520, 420))]);
    let mut snapped_peak = dragging.clone();
    snapped_peak.snap_guides = Some(SnapGuides {
        corner: at(520, 420),
        anchor: at(200, 180),
        x: Some(520),
        y: Some(420),
        pulse: 255,
        fade: 255,
        pos_qpx: None,
        dir: [0, 0],
        tether: None,
    });
    let mut snapped_settled = snapped_peak.clone();
    snapped_settled.snap_guides = Some(SnapGuides {
        pulse: 0,
        ..snapped_peak.snap_guides.unwrap()
    });
    for pair in [&dragging, &snapped_peak, &snapped_settled, &dragging].windows(2) {
        let changed = scene.marks(pair[0], pair[1]);
        assert!(covered(&changed) > 0, "{changed:?}");
    }

    // 2. Standing selection with handles: luminous edge under brackets + feathered tails.
    let selected = dragging.pointer(&[Pointer::Up(at(520, 420))]);
    let mut selected_snapped = selected.clone();
    selected_snapped.snap_guides = snapped_settled.snap_guides;
    let changed = scene.marks(&selected, &selected_snapped);
    assert!(covered(&changed) > 0, "{changed:?}");
    let back = scene.marks(&selected_snapped, &selected);
    assert!(covered(&back) > 0, "{back:?}");

    // 3. Pre-drag start-corner snap reticle (no selection yet, corner == anchor).
    let idle = Frame::new(Mode::Rectangle, Vec::new());
    let mut start_corner_peak = idle.clone();
    start_corner_peak.snap_guides = Some(SnapGuides {
        corner: at(200, 180),
        anchor: at(200, 180),
        x: Some(200),
        y: Some(180),
        pulse: 255,
        fade: 255,
        pos_qpx: Some([200 * 4 + 2, 180 * 4 - 1]),
        dir: [1, 1],
        tether: Some(at(206, 185)),
    });
    let mut start_corner_settled = start_corner_peak.clone();
    start_corner_settled.snap_guides = Some(SnapGuides {
        pulse: 0,
        pos_qpx: Some([200 * 4, 180 * 4]),
        tether: None,
        ..start_corner_peak.snap_guides.unwrap()
    });
    let mut start_edge_only = idle.clone();
    start_edge_only.snap_guides = Some(SnapGuides {
        corner: at(200, 220),
        anchor: at(200, 220),
        x: Some(200),
        y: None,
        pulse: 0,
        fade: 180,
        pos_qpx: Some([200 * 4, 220 * 4]),
        dir: [1, 0],
        tether: Some(at(205, 220)),
    });
    for pair in [
        &idle,
        &start_corner_peak,
        &start_corner_settled,
        &start_edge_only,
        &idle,
    ]
    .windows(2)
    {
        let changed = scene.marks(pair[0], pair[1]);
        assert!(covered(&changed) > 0, "{changed:?}");
    }
}

fn morph_selection() -> (Rect, Frame) {
    let zone = rect(160, 120, 680, 420);
    let selected = selected_rectangle(at(zone.left, zone.top), at(zone.right - 1, zone.bottom - 1));
    (zone, selected)
}

fn check_morph_frames(seq: &[Frame]) {
    let scene = Scene::new();
    for pair in seq.windows(2) {
        let changed = scene.marks(&pair[0], &pair[1]);
        assert!(covered(&changed) > 0, "{changed:?}");
    }
}

fn check_record_morph(
    zone: Rect,
    selected: Frame,
    from: Arc<Bar>,
    phases: &[(f32, Option<f32>)],
) -> (Vec<Frame>, Arc<Bar>) {
    use snip_render::{RecMic, RecordBarState, RecordMorph};
    let state = RecordBarState {
        paused: false,
        elapsed_ms: 0,
        system_sound: true,
        mic: RecMic::Off,
    };
    let to = Arc::new(snip_render::record_bar_counting(zone, MONITOR, 125, &state));

    let frame_at = |t: f32, marks: Option<f32>| Frame {
        exiting: true,
        record_morph: Some(RecordMorph {
            from: Arc::clone(&from),
            to: Arc::clone(&to),
            state,
            t,
        }),
        exiting_marks_fade: marks,
        ..selected.clone()
    };
    let cleared = Frame {
        exiting: true,
        record_morph: None,
        exiting_marks_fade: None,
        ..selected.clone()
    };

    let mut seq: Vec<_> = phases
        .iter()
        .map(|&(t, marks)| frame_at(t, marks))
        .collect();
    seq.push(cleared);
    check_morph_frames(&seq);
    (seq, to)
}

#[test]
fn record_morph_and_exiting_marks_fade_paint_identically_by_parts() {
    use snip_render::{RecordAction, TextTools, ToolbarKind};

    let (zone, selected) = morph_selection();
    let from = snip_render::markup_toolbar(
        ToolbarKind::Overlay,
        125,
        snip_draw::Tool::Select,
        &snip_draw::default_style(),
        false,
        false,
        TextTools::Off,
        RecordAction::Available,
    );
    let from_pos = snip_render::place_toolbar(zone, from.rect.size(), MONITOR, 10);
    let from = Arc::new(from.translate(from_pos.x, from_pos.y));
    check_record_morph(
        zone,
        selected,
        from,
        &[(0.0, Some(1.0)), (0.45, Some(0.55)), (1.0, None)],
    );
}

#[test]
fn start_bar_record_morph_paints_identically_by_parts_and_keeps_shared_controls_opaque() {
    use snip_render::{RecMic, StartBarState};

    let (zone, selected) = morph_selection();
    let start_state = StartBarState {
        size: snip_geometry::Size { w: 520, h: 300 },
        system_sound: true,
        mic: RecMic::Off,
    };
    let from = Arc::new(snip_render::start_bar(zone, MONITOR, 125, &start_state));
    let (seq, to) = check_record_morph(
        zone,
        selected,
        from,
        &[
            (0.0, Some(1.0)),
            (0.38, Some(0.62)),
            (0.75, Some(0.25)),
            (1.0, None),
        ],
    );

    // Verify shared controls (RecSystemSound, RecMicrophone) and the Start/Stop accent fill
    // do not dip in opacity at mid-morph (t = 0.38).
    let scene = Scene::new();
    let paint = |f: &Frame| scene.frame(f, &Backdrop::new(0.4), paint_marks);
    let pic_start = paint(&seq[0]);
    let pic_mid = paint(&seq[1]);
    let pic_end = paint(&seq[3]);

    let close_px = |a: Option<[u8; 4]>, b: Option<[u8; 4]>| match (a, b) {
        (Some(a), Some(b)) => a.into_iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2),
        _ => false,
    };

    let sound = to
        .controls
        .iter()
        .find(|c| c.id == ControlId::RecSystemSound)
        .unwrap()
        .rect;
    for y in sound.top + 4..sound.bottom - 4 {
        for x in sound.left + 4..sound.right - 4 {
            let (ux, uy) = (x as u32, y as u32);
            let p0 = pic_start.pixel(ux, uy);
            let pm = pic_mid.pixel(ux, uy);
            let p1 = pic_end.pixel(ux, uy);
            assert!(
                close_px(pm, p1),
                "RecSystemSound dipped at ({x}, {y}) during Start->Record morph: mid={pm:?} end={p1:?}"
            );
            assert!(
                close_px(p0, p1),
                "RecSystemSound shifted at ({x}, {y}) between t=0 and t=1: start={p0:?} end={p1:?}"
            );
        }
    }
    let stop = to
        .controls
        .iter()
        .find(|c| c.id == ControlId::RecStop)
        .unwrap()
        .rect;
    // Sample the accent fill just inside the Start/Stop button's top-right fill interior
    // (away from the centred glyph and label).
    let (fill_x, fill_y) = ((stop.right - 8) as u32, (stop.top + 8) as u32);
    assert!(
        close_px(pic_mid.pixel(fill_x, fill_y), pic_end.pixel(fill_x, fill_y)),
        "Start/Stop accent fill dipped at t=0.38: mid={:?} end={:?}",
        pic_mid.pixel(fill_x, fill_y),
        pic_end.pixel(fill_x, fill_y),
    );
    assert!(
        close_px(
            pic_start.pixel(fill_x, fill_y),
            pic_end.pixel(fill_x, fill_y)
        ),
        "Start/Stop accent fill differed between t=0 and t=1: start={:?} end={:?}",
        pic_start.pixel(fill_x, fill_y),
        pic_end.pixel(fill_x, fill_y),
    );
}

#[test]
fn standing_strip_morph_paints_identically_by_parts() {
    use snip_render::{RecMic, RecordAction, StartBarState, StripMorph, TextTools, ToolbarKind};

    let (zone, selected) = morph_selection();
    let markup = snip_render::markup_toolbar(
        ToolbarKind::Overlay,
        125,
        snip_draw::Tool::Select,
        &snip_draw::default_style(),
        false,
        false,
        TextTools::Off,
        RecordAction::Hidden,
    );
    let pos = snip_render::place_toolbar(zone, markup.rect.size(), MONITOR, 10);
    let markup = Arc::new(markup.translate(pos.x, pos.y));
    let start = snip_render::start_bar(
        zone,
        MONITOR,
        125,
        &StartBarState {
            size: snip_geometry::Size { w: 520, h: 300 },
            system_sound: true,
            mic: RecMic::Off,
        },
    );

    let frame_at = |t: f32| Frame {
        strip: Some(start.clone()),
        toolbar_morph: Some(StripMorph {
            from: Arc::clone(&markup),
            t,
        }),
        ..selected.clone()
    };
    let settled = Frame {
        strip: Some(start.clone()),
        toolbar_morph: None,
        ..selected.clone()
    };

    let seq = [frame_at(0.0), frame_at(0.35), frame_at(0.70), settled];
    check_morph_frames(&seq);
}

#[test]
fn snapped_corner_bracket_fades_with_guides_fade() {
    use snip_render::SnapGuides;

    let selected = selected_rectangle(at(100, 100), at(340, 280));
    let guides_at = |fade: u8| SnapGuides {
        corner: at(340, 280),
        anchor: at(100, 100),
        x: Some(340),
        y: Some(280),
        pulse: 0,
        fade,
        ..SnapGuides::default()
    };
    let mut fade_zero = selected.clone();
    fade_zero.snap_guides = Some(guides_at(0));
    let mut fade_half = selected.clone();
    fade_half.snap_guides = Some(guides_at(128));
    let mut fade_full = selected.clone();
    fade_full.snap_guides = Some(guides_at(255));

    // Partial repaint matches full repaint across fade dissolve-out on a handled selection.
    let scene = Scene::new();
    for pair in [&fade_full, &fade_half, &fade_zero, &selected].windows(2) {
        scene.marks(pair[0], pair[1]);
    }
    // At fade == 0, the rendered picture must match having no snap guides pixel-for-pixel;
    // the snapped corner bracket itself lives on `SelectionLine` (verified on `paint_overlay`
    // and in `the_selection_line_is_its_pieces_and_never_the_marks`), never on `paint_marks`.
    let paint_both = |f: &Frame| scene.frame(f, &Backdrop::new(0.4), paint_overlay);
    let paint_m = |f: &Frame| scene.frame(f, &Backdrop::new(0.4), paint_marks);
    assert_eq!(
        paint_m(&fade_zero).bgra,
        paint_m(&selected).bgra,
        "fade == 0 must paint no snap tails on marks"
    );
    let pic_none = paint_both(&selected);
    let pic_zero = paint_both(&fade_zero);
    let pic_half = paint_both(&fade_half);
    let pic_full = paint_both(&fade_full);
    assert_eq!(
        pic_zero.bgra, pic_none.bgra,
        "fade == 0 must paint no snap accent"
    );
    // Sample a pixel on the SE corner bracket arm: half fade must differ from both full and none.
    let px_none = pic_none.pixel(339, 279).unwrap();
    let px_half = pic_half.pixel(339, 279).unwrap();
    let px_full = pic_full.pixel(339, 279).unwrap();
    assert_ne!(
        px_half, px_full,
        "half fade bracket should not pop at full accent"
    );
    assert_ne!(
        px_half, px_none,
        "half fade bracket should still carry partial accent"
    );
    // And `selection_line_of` carries `snap: None` at fade == 0 and `Some` at fade > 0.
    let snap = |f: &Frame| {
        let accent = [0xd4, 0x78, 0x00, 0xff];
        selection_line_of(
            &f.selection,
            &f.motion(),
            None,
            f.snap_guides,
            accent,
            false,
        )
        .unwrap()
        .snap
    };
    assert!(snap(&fade_zero).is_none());
    assert!(snap(&fade_half).is_some());
}

/// Composite the pieces and check that disjoint groups never cover a pixel twice.
fn blit(dst: &mut Bitmap, src: &Bitmap, pieces: &[LinePiece], check_disjoint: bool) {
    let mut seen = if check_disjoint {
        vec![false; (W * H) as usize]
    } else {
        Vec::new()
    };
    let src_w = src.size.w as usize;
    let src_px = src.bgra.as_chunks::<4>().0;
    let dst_px = dst.bgra.as_chunks_mut::<4>().0;
    for piece in pieces {
        let shown = piece.shown();
        for y in shown.top.max(0)..shown.bottom.min(H as i32) {
            let sy = (y - piece.offset.1).div_euclid(piece.scale.1) as usize;
            let src_row = sy * src_w;
            let dst_row = y as usize * W as usize;
            for x in shown.left.max(0)..shown.right.min(W as i32) {
                let i = dst_row + x as usize;
                if check_disjoint {
                    assert!(!seen[i], "pieces overlap at ({x}, {y})");
                    seen[i] = true;
                }
                let sx = (x - piece.offset.0).div_euclid(piece.scale.0) as usize;
                let s = src_px[src_row + sx];
                if s[3] == 0 {
                    continue;
                }
                if s[3] == 255 {
                    dst_px[i] = s;
                    continue;
                }
                let d = &mut dst_px[i];
                let keep = 1.0 - f32::from(s[3]) / 255.0;
                for c in 0..4 {
                    let v = f32::from(s[c]) + keep * f32::from(d[c]);
                    d[c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

fn compose_over(dst: &mut Bitmap, src: &Bitmap) {
    for (d, &s) in dst
        .bgra
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.bgra.as_chunks::<4>().0)
    {
        if s[3] == 0 {
            continue;
        }
        if s[3] == 255 {
            *d = s;
            continue;
        }
        let keep = 1.0 - f32::from(s[3]) / 255.0;
        for c in 0..4 {
            let v = f32::from(s[c]) + keep * f32::from(d[c]);
            d[c] = v.round().clamp(0.0, 255.0) as u8;
        }
    }
}

#[track_caller]
fn assert_composition(label: &str, composed: &Bitmap, direct: &Bitmap) {
    let mut worst = 0u8;
    let mut worst_at = (0u32, 0u32);
    for (i, (&a, &b)) in composed
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(direct.bgra.as_chunks::<4>().0)
        .enumerate()
    {
        if a == b {
            continue;
        }
        let d = a[0]
            .abs_diff(b[0])
            .max(a[1].abs_diff(b[1]))
            .max(a[2].abs_diff(b[2]))
            .max(a[3].abs_diff(b[3]));
        if d > worst {
            worst = d;
            worst_at = (i as u32 % W, i as u32 / W);
        }
    }
    assert!(
        worst <= 2,
        "{label}: SelectionLine pieces differ from paint_overlay by {worst} at {worst_at:?}"
    );
}

fn blit_base(
    r: &Renderer,
    dst: &mut Bitmap,
    view: &OverlayView<'_>,
    sel: &SelectionLineView,
    scale: u32,
    rect: Rect,
    check_disjoint: bool,
) {
    let base_tpl = selection_base_template_for(scale, sel.thin, rect.size());
    let side = base_tpl.size as u32;
    let base = paint_offscreen(r, Size { w: side, h: side }, |p| {
        p.clear([0, 0, 0, 0]);
        paint_selection_base(
            p,
            base_tpl.window,
            scale,
            view.dim,
            view.dark,
            sel.thin,
            sel.shadow,
            sel.outline_opacity,
        );
    });
    blit(dst, &base, &line_pieces(&base_tpl, rect), check_disjoint);
}

fn handle_pieces(
    r: &Renderer,
    sel: &SelectionLineView,
    scale: u32,
    rect: Rect,
) -> (Bitmap, SelectionHandlePieces) {
    let htpl = handles_template_for(scale, sel.thin, sel.handle_grow, rect.size());
    let hbmp = paint_offscreen(r, htpl.size, |p| {
        p.clear([0, 0, 0, 0]);
        paint_selection_handles(p, &htpl, sel.handle_opacity);
    });
    let hpieces = selection_handle_pieces(&htpl, rect);
    (hbmp, hpieces)
}

fn blit_dashes(dst: &mut Bitmap, sel: &SelectionLineView, scale: u32, rect: Rect) {
    let spec = selection_dash_spec(scale, sel.thin, sel.gap, sel.step, sel.outline_opacity);
    let horiz = paint_dash_strip(true, &spec, W + spec.period);
    let vert = paint_dash_strip(false, &spec, H + spec.period);
    let dp = selection_dash_pieces(&spec, rect, MONITOR.size());
    blit(dst, &horiz, &[dp[0]], false);
    blit(dst, &vert, &[dp[1]], false);
    blit(dst, &horiz, &[dp[2]], false);
    blit(dst, &vert, &[dp[3]], false);
}

fn line_layer(
    r: &Renderer,
    view: &OverlayView<'_>,
    sel: &SelectionLineView,
    scale: u32,
    rect: Rect,
    show_handles: bool,
) -> Bitmap {
    let mut layer = Bitmap::new(MONITOR.size());
    blit_base(r, &mut layer, view, sel, scale, rect, true);
    let handle_data = show_handles.then(|| handle_pieces(r, sel, scale, rect));
    if let Some((bmp, pieces)) = &handle_data {
        // The four corners never overlap; on ultra-narrow rects (< pill width) opposite
        // side pills legitimately overlap, matching `paint_frame`'s sequential pill draws.
        blit(&mut layer, bmp, &pieces.halo[..4], true);
        blit(&mut layer, bmp, &pieces.halo[4..], false);
    }
    blit_dashes(&mut layer, sel, scale, rect);
    if let Some((bmp, pieces)) = &handle_data {
        blit(&mut layer, bmp, &pieces.white[..4], true);
        blit(&mut layer, bmp, &pieces.white[4..], false);
    }
    layer
}

fn line_selection(layout: Layout, rect: Rect, released: bool) -> Selection {
    let mut selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 1);
    let end = at(rect.right - 1, rect.bottom - 1);
    selection.on_pointer(Pointer::Down(at(rect.left, rect.top)));
    selection.on_pointer(Pointer::Move(end));
    if released {
        selection.on_pointer(Pointer::Up(end));
    }
    selection
}

fn single_monitor_line(scale: u32, rect: Rect, released: bool) -> (Selection, Bar) {
    let mon = crate::common::monitor(MONITOR, scale);
    let bar = capture_bar(&mon, Mode::Rectangle, false, false, false, false);
    let layout = Layout::new(vec![mon]).unwrap();
    (line_selection(layout, rect, released), bar)
}

fn line_view<'a>(
    selection: &'a Selection,
    bar: &'a Bar,
    monitor: Rect,
    motion: &'a Motion,
    backdrop: &'a Backdrop,
) -> OverlayView<'a> {
    OverlayView {
        selection,
        bar,
        strip: None,
        focus: None,
        monitor,
        dim: 0.6,
        size_label: None,
        dark: true,
        accent: [0xd4, 0x78, 0x00, 0xff],
        motion,
        backdrop,
        transparency: true,
        exiting: false,
        markup: MarkupView::default(),
    }
}

#[track_caller]
fn line_of(view: &OverlayView<'_>, label: &str) -> SelectionLineView {
    selection_line_of(
        view.selection,
        view.motion,
        view.markup.extractor.as_ref(),
        view.markup.snap_guides,
        view.accent,
        view.exiting,
    )
    .unwrap_or_else(|| panic!("{label} has no selection line"))
}

#[test]
fn snapped_resize_draws_no_handles_on_marks() {
    use snip_render::SnapGuides;

    let scene = Scene::new();
    let r = &scene.renderer;
    let mut selected = selected_rectangle(at(100, 100), at(340, 280));
    selected.label = None;
    selected.snap_guides = Some(SnapGuides {
        corner: at(340, 280),
        anchor: at(100, 100),
        x: Some(340),
        y: None,
        pulse: 160,
        fade: 180,
        ..SnapGuides::default()
    });
    let backdrop = Backdrop::new(0.4);
    let marks = scene.frame(&selected, &backdrop, paint_marks);
    // On a full marks repaint while resizing against a magnetic edge, marks must draw ZERO
    // white brackets, ZERO side pills, ZERO snapped edges, and ZERO snapped corner brackets
    // (only the external feathered snap tails outside the rectangle).
    for (label, x, y) in [
        ("NW unsnapped corner bracket", 101u32, 101u32),
        ("SW unsnapped corner bracket", 101, 279),
        ("top side pill", 220, 101),
        ("left side pill", 101, 190),
        ("right side pill on snapped edge", 339, 190),
        ("SE snapped corner bracket", 339, 279),
    ] {
        assert_eq!(
            marks.pixel(x, y),
            Some([0, 0, 0, 0]),
            "{label} at ({x},{y}) must not be drawn on marks"
        );
    }

    // Verify pixel-for-pixel composition (`<= 2/255` everywhere) of `SelectionLine` (with
    // snapped edges strictly beneath the single white handle pass and the accent corner
    // bracket above it) + `paint_marks` (external snap tails only) against `paint_overlay`
    // across 100%, 125%, 150% DPI, single/both axes, partial fade, lock pulse, partial
    // handle opacity, and a tiny 9x9 snapped selection.
    let check_snap =
        |label: &str, scale: u32, rect: Rect, guides: SnapGuides, handle_opacity: f32| {
            let (selection, bar) = single_monitor_line(scale, rect, true);
            let motion = Motion {
                bar_away: true,
                marks: SelectionMotion {
                    handles: Some((1.0, handle_opacity)),
                    ..SelectionMotion::SETTLED
                },
                ..Motion::SETTLED
            };
            let mut view = line_view(&selection, &bar, MONITOR, &motion, &backdrop);
            view.markup.snap_guides = Some(guides);
            let sel = line_of(&view, label);
            assert!(sel.snap.is_some(), "{label}: expected snap view");
            let direct = scene.overlay(&view);
            let marks_bmp =
                paint_offscreen(r, MONITOR.size(), |p| paint_marks(p, &scene.image, &view));
            let mut composed = scene.line_background(&view);

            // Mirror DirectComposition's exact composition order at opacity 1.0 (`SetEffect(None)`):
            // base -> handle halo -> dashes -> snap edges -> handle white (one pass) -> snap bracket
            // -> marks (external snap tails only).
            blit_base(r, &mut composed, &view, &sel, scale, sel.rect, false);
            let (hbmp, hpieces) = handle_pieces(r, &sel, scale, sel.rect);
            blit(&mut composed, &hbmp, &hpieces.halo, false);

            blit_dashes(&mut composed, &sel, scale, sel.rect);

            let stpl = selection_snap_template(scale, &sel).unwrap();
            let sbmp = paint_offscreen(r, stpl.size, |p| {
                p.clear([0, 0, 0, 0]);
                paint_selection_snap(p, &stpl);
            });
            let spieces = selection_snap_pieces(&stpl, sel.rect);
            blit(&mut composed, &sbmp, &spieces.edges, false);
            blit(&mut composed, &hbmp, &hpieces.white, false);
            blit(&mut composed, &sbmp, &[spieces.bracket], false);
            compose_over(&mut composed, &marks_bmp);

            assert_composition(label, &composed, &direct);
        };

    let r_big = rect(160, 140, 520, 420);
    let r_tiny = rect(200, 200, 209, 209);
    check_snap(
        "snapped X-only SE 100% partial alpha",
        100,
        r_big,
        SnapGuides {
            corner: at(519, 419),
            anchor: at(160, 140),
            x: Some(520),
            y: None,
            pulse: 200,
            fade: 180,
            ..SnapGuides::default()
        },
        0.65,
    );
    check_snap(
        "snapped Y-only NW 150% full",
        150,
        r_big,
        SnapGuides {
            corner: at(160, 140),
            anchor: at(519, 419),
            x: None,
            y: Some(140),
            pulse: 0,
            fade: 255,
            ..SnapGuides::default()
        },
        1.0,
    );
    check_snap(
        "snapped XY SE 150% lock pulse",
        150,
        r_big,
        SnapGuides {
            corner: at(519, 419),
            anchor: at(160, 140),
            x: Some(520),
            y: Some(420),
            pulse: 220,
            fade: 255,
            ..SnapGuides::default()
        },
        1.0,
    );
    check_snap(
        "snapped XY NE 125% partial fade",
        125,
        r_big,
        SnapGuides {
            corner: at(519, 140),
            anchor: at(160, 419),
            x: Some(520),
            y: Some(140),
            pulse: 90,
            fade: 128,
            ..SnapGuides::default()
        },
        0.8,
    );
    check_snap(
        "snapped tiny 9x9 SE 150%",
        150,
        r_tiny,
        SnapGuides {
            corner: at(208, 208),
            anchor: at(200, 200),
            x: Some(209),
            y: Some(209),
            pulse: 150,
            fade: 255,
            ..SnapGuides::default()
        },
        1.0,
    );
}

/// The line over a window has one drawer, the compositor's zone line: the marks draw
/// nothing of it (a frame with a window lit is the frame with none), and the zone line's
/// eight pieces of its template, moved and stretched, come out as the line painted round
/// the window, at any size, with no piece over another.
#[test]
fn the_zone_line_is_its_template_s_pieces_and_never_the_marks() {
    let scene = Scene::new();
    let r = &scene.renderer;
    let backdrop = Backdrop::new(0.6);
    let window = rect(200, 150, 900, 600);
    let info = || WindowInfo {
        id: 1,
        bounds: window,
        title: "window".to_owned(),
    };
    let marks = |frame: &Frame| scene.frame(frame, &backdrop, paint_marks);
    let lit = Frame::new(Mode::Window, vec![info()]).pointer(&[Pointer::Move(at(500, 400))]);
    let unlit = Frame::new(Mode::Window, vec![info()]).pointer(&[Pointer::Move(at(1100, 700))]);
    assert_eq!(lit.selection.hover_rect(), Some(window));
    assert_eq!(unlit.selection.hover_rect(), None);
    assert!(
        marks(&lit).bgra == marks(&unlit).bgra,
        "the marks draw a line"
    );
    assert!(!footprint(&lit.view(&backdrop, &lit.motion())).shows_marks());

    let scale = monitor().scale_percent;
    let t = line_template(scale);
    let side = t.size as u32;
    let highlight =
        |size, bounds| paint_offscreen(r, size, |p| paint_highlight(p, bounds, scale, 0.6, true));
    let template = highlight(Size { w: side, h: side }, t.window);
    let small = rect(40, 700, 52, 740);
    for window in [window, small] {
        let direct = highlight(MONITOR.size(), window);
        let mut composed = vec![[0u8; 4]; (W * H) as usize];
        let mut covered = vec![false; (W * H) as usize];
        for piece in line_pieces(&t, window) {
            let shown = piece.shown();
            for y in shown.top.max(0)..shown.bottom.min(H as i32) {
                for x in shown.left.max(0)..shown.right.min(W as i32) {
                    let i = (y as u32 * W + x as u32) as usize;
                    assert!(!covered[i], "two pieces at {x},{y}");
                    covered[i] = true;
                    let sx = (x - piece.offset.0).div_euclid(piece.scale.0);
                    let sy = (y - piece.offset.1).div_euclid(piece.scale.1);
                    composed[i] = template.pixel(sx as u32, sy as u32).unwrap();
                }
            }
        }
        let mut worst = 0u8;
        // A window narrower than two corners has them meet halfway: only its outside is
        // the same.
        let exact = window.width() as i32 > 2 * t.inner && window.height() as i32 > 2 * t.inner;
        for y in 0..H {
            for x in 0..W {
                let inside = x as i32 >= window.left
                    && (x as i32) < window.right
                    && y as i32 >= window.top
                    && (y as i32) < window.bottom;
                if !exact && inside {
                    continue;
                }
                let (c, d) = (composed[(y * W + x) as usize], direct.pixel(x, y).unwrap());
                for k in 0..4 {
                    worst = worst.max(c[k].abs_diff(d[k]));
                }
            }
        }
        assert!(worst <= 2, "{window:?}: the pieces differ by {worst}");
    }
}

/// A rectangle selection's cutout shadow, outline halo, dashed white line, corner brackets
/// and side handles are owned by the compositor's selection line (committed atomically with
/// the dim's bands): the marks layer draws nothing of them, and the selection line's pieces
/// compose identically (within 2/255) to `paint_overlay` across dragging, standing (even/odd
/// and tiny rects), Text extractor (`thin`), animated `gap`/`step`/`grow`/`opacity`, and
/// off-monitor clipping at 100% and 150% DPI.
#[test]
fn the_selection_line_is_its_pieces_and_never_the_marks() {
    let scene = Scene::new();
    let r = &scene.renderer;
    let backdrop = Backdrop::new(0.6);
    let marks = |frame: &Frame| scene.frame(frame, &backdrop, paint_marks);
    let none = Frame::new(Mode::Rectangle, Vec::new());
    let without_selection = marks(&none);
    // Dragging below the capture bar (so bar acrylic does not overlap the hole), with no
    // size label: the marks layer must match having no selection at all.
    let mut dragging = none
        .clone()
        .pointer(&[Pointer::Down(at(200, 300)), Pointer::Move(at(700, 650))]);
    dragging.label = None;
    assert!(
        marks(&dragging).bgra == without_selection.bgra,
        "the marks layer drew a dragging rectangle's outline or shadow"
    );
    // Released (standing selection with handles), still below the bar and without a label:
    // the marks layer draws none of the outline, shadow, corner brackets or side handles.
    let mut selected = dragging.clone().pointer(&[Pointer::Up(at(700, 650))]);
    selected.label = None;
    assert!(
        marks(&selected).bgra == without_selection.bgra,
        "the marks layer drew a selected rectangle's outline, shadow or handles"
    );

    struct Pose {
        released: bool,
        thin: bool,
        gap: f32,
        step: f32,
        handles: (f32, f32),
        exiting_fade: Option<f32>,
    }
    const STANDING: Pose = Pose {
        released: true,
        thin: false,
        gap: 1.0,
        step: 0.0,
        handles: (1.0, 1.0),
        exiting_fade: None,
    };
    const DRAGGING: Pose = Pose {
        released: false,
        handles: (0.0, 0.0),
        ..STANDING
    };

    let mut bg_cache = std::collections::HashMap::<Rect, Bitmap>::new();
    let mut dash_cache =
        std::collections::HashMap::<(u32, bool, u32, u32, u32), (Bitmap, Bitmap)>::new();

    let mut check_case = |label: &str, scale: u32, rect: Rect, pose: Pose| {
        let (selection, bar) = single_monitor_line(scale, rect, pose.released);
        let motion = Motion {
            bar_away: true,
            marks: SelectionMotion {
                gap: Some(pose.gap),
                step: Some(pose.step),
                handles: Some(pose.handles),
                ..SelectionMotion::SETTLED
            },
            exiting_marks_fade: pose.exiting_fade,
            ..Motion::SETTLED
        };
        let mut view = line_view(&selection, &bar, MONITOR, &motion, &backdrop);
        view.exiting = pose.exiting_fade.is_some();
        view.markup.extractor = pose.thin.then_some(ExtractorView {
            glow: None,
            marks: true,
            lines: None,
        });
        let sel = line_of(&view, label);
        let mut layer = Bitmap::new(MONITOR.size());
        blit_base(r, &mut layer, &view, &sel, scale, sel.rect, true);
        let show_handles = sel.handles && sel.handle_opacity > 0.0;
        let handle_data = show_handles.then(|| handle_pieces(r, &sel, scale, sel.rect));
        if let Some((bmp, pieces)) = &handle_data {
            blit(&mut layer, bmp, &pieces.halo[..4], true);
            blit(&mut layer, bmp, &pieces.halo[4..], false);
        }
        let spec = selection_dash_spec(scale, sel.thin, sel.gap, sel.step, sel.outline_opacity);
        let dash_key = (
            scale,
            sel.thin,
            sel.gap.to_bits(),
            sel.step.to_bits(),
            sel.outline_opacity.to_bits(),
        );
        let (horiz, vert) = dash_cache.entry(dash_key).or_insert_with(|| {
            (
                paint_dash_strip(true, &spec, W + spec.period),
                paint_dash_strip(false, &spec, H + spec.period),
            )
        });
        let dp = selection_dash_pieces(&spec, sel.rect, MONITOR.size());
        blit(&mut layer, horiz, &[dp[0]], false);
        blit(&mut layer, vert, &[dp[1]], false);
        blit(&mut layer, horiz, &[dp[2]], false);
        blit(&mut layer, vert, &[dp[3]], false);
        if let Some((bmp, pieces)) = &handle_data {
            blit(&mut layer, bmp, &pieces.white[..4], true);
            blit(&mut layer, bmp, &pieces.white[4..], false);
        }

        // Paint `direct` first, then compose `layer` over the dim-only baseline (cached by
        // selection rect, since all cases share the same monitor/dim/theme) and compare.
        let direct = scene.overlay(&view);
        let mut composed = bg_cache
            .entry(sel.rect)
            .or_insert_with(|| scene.line_background(&view))
            .clone();
        compose_over(&mut composed, &layer);
        assert_composition(label, &composed, &direct);
    };

    let r_even = rect(200, 200, 640, 520);
    let r_odd = rect(201, 201, 642, 522);
    let r_tiny_sq = rect(300, 300, 316, 316);
    let r_small_sq = rect(300, 300, 340, 340);
    let r_narrow = rect(300, 200, 340, 440);
    let r_short = rect(200, 300, 440, 340);
    let r_clip = rect(-40, -30, 320, 260);

    check_case("drag 100%", 100, r_even, DRAGGING);
    check_case("drag 150%", 150, r_odd, DRAGGING);
    check_case("standing even 100%", 100, r_even, STANDING);
    check_case("standing odd 100%", 100, r_odd, STANDING);
    check_case("standing even 150%", 150, r_even, STANDING);
    check_case("standing odd 150%", 150, r_odd, STANDING);
    check_case("tiny 16x16", 100, r_tiny_sq, STANDING);
    check_case("small 40x40", 100, r_small_sq, STANDING);
    check_case("narrow 40x240", 100, r_narrow, STANDING);
    check_case("short 240x40", 100, r_short, STANDING);
    check_case(
        "extractor thin 150%",
        150,
        r_even,
        Pose {
            thin: true,
            ..STANDING
        },
    );
    check_case(
        "zone morph solid",
        150,
        r_even,
        Pose {
            gap: 0.0,
            handles: (0.4, 0.6),
            ..STANDING
        },
    );
    check_case(
        "zone morph mid",
        150,
        r_even,
        Pose {
            gap: 0.5,
            step: 0.35,
            handles: (0.65, 0.8),
            ..STANDING
        },
    );
    check_case(
        "exiting marks fade",
        125,
        r_even,
        Pose {
            exiting_fade: Some(0.55),
            ..STANDING
        },
    );
    check_case("clipped off-monitor", 100, r_clip, STANDING);

    // Finding 5: tiny standing and dragging selections across 100%, 125%, 150%, 200% DPI,
    // monitor edges, thin (Text extractor), and exit fades.
    let r_9x9 = rect(200, 200, 209, 209);
    let r_6x6 = rect(200, 200, 206, 206);
    let r_16x16 = rect(200, 200, 216, 216);
    let r_9x240 = rect(200, 150, 209, 390);
    let r_240x9 = rect(150, 200, 390, 209);
    let r_9x30 = rect(200, 200, 209, 230);
    let r_30x9 = rect(200, 200, 230, 209);
    let r_edge_tl = rect(0, 0, 120, 90);
    let r_edge_br = rect(W as i32 - 120, H as i32 - 90, W as i32, H as i32);

    check_case("tiny 9x9 standing 150%", 150, r_9x9, STANDING);
    check_case("tiny 9x9 standing 125%", 125, r_9x9, STANDING);
    check_case("tiny 9x9 standing 200%", 200, r_9x9, STANDING);
    check_case("tiny 6x6 standing 150%", 150, r_6x6, STANDING);
    check_case("tiny 16x16 standing 150%", 150, r_16x16, STANDING);
    check_case("tiny narrow 9x240 standing 150%", 150, r_9x240, STANDING);
    check_case("tiny short 240x9 standing 150%", 150, r_240x9, STANDING);
    check_case(
        "tiny bridge narrow 9x30 standing 150%",
        150,
        r_9x30,
        STANDING,
    );
    check_case(
        "tiny bridge short 30x9 standing 150%",
        150,
        r_30x9,
        STANDING,
    );
    check_case("tiny 9x9 dragging 150%", 150, r_9x9, DRAGGING);
    check_case("tiny 6x6 dragging 150%", 150, r_6x6, DRAGGING);
    check_case(
        "tiny 9x9 thin 150%",
        150,
        r_9x9,
        Pose {
            thin: true,
            ..STANDING
        },
    );
    check_case(
        "tiny 9x9 thin dragging 125%",
        125,
        r_9x9,
        Pose {
            thin: true,
            ..DRAGGING
        },
    );
    check_case(
        "tiny 9x9 exit fade 150%",
        150,
        r_9x9,
        Pose {
            exiting_fade: Some(0.55),
            ..STANDING
        },
    );
    check_case(
        "dragging exit fade 150%",
        150,
        r_even,
        Pose {
            exiting_fade: Some(0.45),
            ..DRAGGING
        },
    );
    check_case("monitor edge top-left 150%", 150, r_edge_tl, STANDING);
    check_case("monitor edge bottom-right 125%", 125, r_edge_br, STANDING);
    check_case("monitor full bounds 150%", 150, MONITOR, STANDING);

    // Monitor crossing: selection spanning two side-by-side monitors (including a monitor with
    // non-zero virtual-desktop origin), verified pixel-for-pixel on both windows.
    let left = rect(-(W as i32), 0, 0, H as i32);
    let right = rect(W as i32, 0, (2 * W) as i32, H as i32);
    for &(label, mon_bounds, scale) in &[
        ("monitor crossing left 150%", MONITOR, 150u32),
        ("monitor crossing right 150%", right, 150u32),
        ("monitor crossing negative-origin 125%", left, 125u32),
    ] {
        let left_mon = crate::common::monitor(left, scale);
        let mid_mon = Monitor {
            id: MonitorId(2),
            ..crate::common::monitor(MONITOR, scale)
        };
        let right_mon = Monitor {
            id: MonitorId(3),
            ..crate::common::monitor(right, scale)
        };
        let bar = capture_bar(&mid_mon, Mode::Rectangle, false, false, false, false);
        let layout = Layout::new(vec![left_mon, mid_mon, right_mon]).unwrap();
        let cross = if mon_bounds.left < 0 {
            rect(-220, 140, 260, 420)
        } else {
            rect(W as i32 - 220, 140, W as i32 + 260, 420)
        };
        let selection = line_selection(layout, cross, true);
        let motion = Motion {
            bar_away: true,
            ..Motion::SETTLED
        };
        let view = line_view(&selection, &bar, mon_bounds, &motion, &backdrop);
        let sel = line_of(&view, label);
        let local_rect = sel.rect.translate(-mon_bounds.left, -mon_bounds.top);
        let layer = line_layer(r, &view, &sel, scale, local_rect, true);

        let translated = |view: &OverlayView<'_>| {
            paint_offscreen(r, MONITOR.size(), |p| {
                p.translate(-mon_bounds.left as f32, -mon_bounds.top as f32, |p| {
                    paint_overlay(p, &scene.image, view);
                });
            })
        };
        let direct = translated(&view);
        let mut composed = translated(&OverlayView {
            exiting: true,
            ..view
        });
        compose_over(&mut composed, &layer);
        assert_composition(label, &composed, &direct);
    }
}

fn zone_windows(zone_a: Rect, zone_b: Rect) -> Vec<WindowInfo> {
    vec![
        WindowInfo {
            id: 1,
            bounds: zone_a,
            title: "zone_a".to_owned(),
        },
        WindowInfo {
            id: 2,
            bounds: zone_b,
            title: "zone_b".to_owned(),
        },
    ]
}

/// Round 5 Finding 1 (High): in `selection_on_marks` fallback with animations on, muting a
/// settled zone (Space) must fade the outgoing hole back to dim and repaint the full hole
/// when the fade ends so the muted zone never stays bright.
#[test]
fn fallback_muted_zone_fades_out_and_repaints_its_hole_at_end() {
    use std::time::Duration;

    let zone_a = rect(160, 180, 480, 420);
    let zone_b = rect(640, 180, 960, 420);
    let windows = zone_windows(zone_a, zone_b);
    let t0 = Instant::now();
    let mut anim = SelectionAnimations::new(true);
    let mut settled =
        Frame::new(Mode::Window, windows.clone()).pointer(&[Pointer::Move(at(300, 300))]);
    settled.selection_on_marks = true;
    assert_eq!(settled.selection.hover_rect(), Some(zone_a));
    anim.update(&settled.selection, 125, t0);
    let t_settled = t0 + Duration::from_secs(1);
    settled.marks = anim.motion(t_settled);
    assert!(settled.marks.light_fade.is_none());

    // Mute (Space -> no hover): outgoing light fade starts over `zone_a`.
    let muted = settled.clone().pointer(&[Pointer::Move(at(50, 50))]);
    assert_eq!(muted.selection.hover_rect(), None);
    anim.update(&muted.selection, 125, t_settled);
    let mut mid_fade = muted.clone();
    mid_fade.marks = anim.motion(t_settled + Duration::from_millis(60));
    assert!(
        mid_fade
            .marks
            .light_fade
            .is_some_and(|f| f.goes() && f.rect == zone_a && f.opacity > 0.1 && f.opacity < 0.9),
        "expected mid-fade outgoing light_fade, got {:?}",
        mid_fade.marks.light_fade
    );

    // Fade finished: `light_fade` is None and `zone_a` must be fully dimmed.
    let mut ended = muted.clone();
    ended.marks = anim.motion(t_settled + Duration::from_millis(400));
    assert!(ended.marks.light_fade.is_none());

    // Incrementally paint settled -> mid_fade -> ended -> another zone lit, verifying every
    // step matches a fresh `paint_marks` pixel-for-pixel and that `zone_a` actually darkens.
    let r = Renderer::new(Backend::Software).unwrap();
    let image = r.image(&pattern()).unwrap();
    let backdrop = Backdrop::new(0.6);
    let size = Size { w: W, h: H };
    let mut target = r.offscreen(size).unwrap();
    let mut paint_whole = |f: &Frame| {
        let m = f.motion();
        let mut p = target.begin().unwrap();
        paint_marks(&mut p, &image, &f.view(&backdrop, &m));
        p.finish().unwrap();
        footprint(&f.view(&backdrop, &m))
    };
    let mut prev_fp = paint_whole(&settled);
    let mut step = |f: &Frame, label: &str| {
        let m = f.motion();
        let view = f.view(&backdrop, &m);
        let fp = footprint(&view);
        let changed = changed_parts(Some(&prev_fp), &fp);
        let mut p = target.begin().unwrap();
        match &changed {
            Changed::Whole => paint_marks(&mut p, &image, &view),
            Changed::Parts(parts) => paint_marks_parts(&mut p, &image, &view, parts),
        }
        p.finish().unwrap();
        let incremental = target.read_back().unwrap();

        let mut fresh_t = r.offscreen(size).unwrap();
        let mut fp_p = fresh_t.begin().unwrap();
        paint_marks(&mut fp_p, &image, &view);
        fp_p.finish().unwrap();
        let fresh = fresh_t.read_back().unwrap();
        assert!(
            incremental.bgra == fresh.bgra,
            "{label}: incremental fallback paint differed from fresh paint_marks (changed={changed:?})"
        );
        prev_fp = fp;
        (changed, incremental)
    };

    let (mid_changed, mid_bmp) = step(&mid_fade, "mid-fade");
    assert!(
        !matches!(&mid_changed, Changed::Parts(p) if p.is_empty()),
        "mid-fade must dirty the outgoing hole"
    );
    // Mid-fade must actually paint the fading dim cover over `zone_a` (0 < alpha < full dim).
    let mid_alpha = mid_bmp.pixel(300, 300).unwrap()[3];
    let outer_alpha = mid_bmp.pixel(50, 50).unwrap()[3];
    assert!(
        mid_alpha > 10 && mid_alpha < outer_alpha,
        "mid-fade must paint partial dim cover inside zone_a (got alpha {mid_alpha}, outer {outer_alpha})"
    );

    let (end_changed, end_bmp) = step(&ended, "fade-ended");
    assert!(
        !matches!(&end_changed, Changed::Parts(p) if p.is_empty()),
        "fade end must invalidate the full outgoing hole"
    );
    let end_alpha = end_bmp.pixel(300, 300).unwrap()[3];
    assert!(
        end_alpha > 100,
        "muted zone must be fully dimmed after fade ends (got alpha {end_alpha})"
    );

    // Lighting another zone afterward must leave `zone_a` dimmed and light `zone_b`.
    let mut other = ended.clone().pointer(&[Pointer::Move(at(800, 300))]);
    anim.update(
        &other.selection,
        125,
        t_settled + Duration::from_millis(400),
    );
    other.marks = anim.motion(t_settled + Duration::from_secs(1));
    let (_, other_bmp) = step(&other, "other-zone-lit");
    assert!(other_bmp.pixel(300, 300).unwrap()[3] > 100);
    assert_eq!(other_bmp.pixel(800, 300).unwrap()[3], 0);
}

/// Round 5 Finding 2 (Medium): moving between two settled zones with animations on in
/// `selection_on_marks` fallback must move the painted bright hole with the live spring
/// rectangle (`motion.light`) instead of holding `bars_light` behind until landing, while
/// leaving the normal compositor path untouched.
#[test]
fn fallback_zone_flight_moves_painted_hole_with_live_light_not_bars_light() {
    use std::time::Duration;

    let zone_a = rect(120, 180, 420, 420);
    let zone_b = rect(720, 180, 1020, 420);
    let windows = zone_windows(zone_a, zone_b);
    let t0 = Instant::now();
    let mut anim = SelectionAnimations::new(true);
    let mut settled_a =
        Frame::new(Mode::Window, windows.clone()).pointer(&[Pointer::Move(at(260, 300))]);
    settled_a.selection_on_marks = true;
    anim.update(&settled_a.selection, 125, t0);
    let t_settled = t0 + Duration::from_secs(1);
    settled_a.marks = anim.motion(t_settled);
    assert_eq!(settled_a.selection.hover_rect(), Some(zone_a));
    assert!(settled_a.marks.light.is_none());

    // Move to `zone_b`: spring flies while `bars_light` still holds `zone_a`.
    let mut flying = settled_a.clone().pointer(&[Pointer::Move(at(860, 300))]);
    assert_eq!(flying.selection.hover_rect(), Some(zone_b));
    anim.update(&flying.selection, 125, t_settled);
    flying.marks = anim.motion(t_settled + Duration::from_millis(32));
    let live = flying
        .marks
        .light
        .expect("spring must be in flight at +32ms");
    assert_eq!(
        flying.marks.bars_light,
        Some(zone_a),
        "bars_light must still hold zone_a during flight"
    );
    assert!(
        live.left > zone_a.left + 20 && live.right < zone_b.right - 20,
        "expected live light between zone_a and zone_b, got {live:?}"
    );

    // Fallback path: incremental paint moves the bright hole to `live`, dimming `zone_a \ live`
    // and brightening `live \ zone_a`.
    let scene = Scene::new();
    let changed = scene.marks(&settled_a, &flying);
    assert!(
        !matches!(&changed, Changed::Parts(p) if p.is_empty()),
        "fallback flight must dirty the moving hole"
    );
    let bmp = scene.frame(&flying, &Backdrop::new(0.6), paint_marks);
    let old_only = ((zone_a.left + 4) as u32, 300);
    let new_only = ((live.right - 4) as u32, 300);
    assert!(
        bmp.pixel(old_only.0, old_only.1).unwrap()[3] > 100,
        "vacated part of zone_a must be dimmed while flying"
    );
    assert_eq!(
        bmp.pixel(new_only.0, new_only.1).unwrap()[3],
        0,
        "leading edge of live light {live:?} must be bright (not stuck on bars_light {zone_a:?})"
    );

    // Landing on `zone_b` also matches incrementally.
    let mut landed = flying.clone();
    landed.marks = anim.motion(t_settled + Duration::from_secs(1));
    assert!(landed.marks.light.is_none());
    scene.marks(&flying, &landed);

    // Normal compositor path (`selection_on_marks == false`) keeps holding `bars_light` steady.
    let mut normal_a = settled_a.clone();
    let mut normal_flying = flying.clone();
    normal_a.selection_on_marks = false;
    normal_flying.selection_on_marks = false;
    assert_eq!(
        scene.marks(&normal_a, &normal_flying),
        Changed::Parts(Vec::new()),
        "normal compositor path must keep bars_light steady during zone flight"
    );
}

/// Round 5 Finding 3 (Medium): in `selection_on_marks` fallback with animations off and no
/// snap guides, releasing a drag at the exact same pixel switches from dashes to handles, so
/// the footprint must dirty the border ring and paint all corner brackets and side handles.
#[test]
fn fallback_drag_release_at_same_pixel_repaints_border_ring_for_handles() {
    let scene = Scene::new();
    let mut dragging = Frame::new(Mode::Rectangle, Vec::new())
        .pointer(&[Pointer::Down(at(100, 140)), Pointer::Move(at(900, 620))]);
    dragging.selection_on_marks = true;
    assert!(dragging.selection.dragging_rect().is_some());
    assert!(dragging.selection.region().is_none());

    // Release at the exact same pixel with animations off (`SelectionMotion::SETTLED`) and no
    // snap guides.
    let released = dragging.clone().pointer(&[Pointer::Up(at(900, 620))]);
    assert_eq!(
        released.selection.region().map(|r| match r {
            snip_geometry::Region::Rect(r) => *r,
            snip_geometry::Region::Path(_) => unreachable!(),
        }),
        dragging.selection.dragging_rect(),
        "release must keep the exact same rectangle"
    );

    // `check` paints `dragging`, computes `changed_parts`, repaints only those parts into the
    // same surface, and asserts pixel-for-pixel equality with fresh `paint_marks(&released)`.
    let changed = scene.marks(&dragging, &released);
    assert!(
        !matches!(&changed, Changed::Parts(p) if p.is_empty()),
        "releasing a drag in fallback mode must dirty the selection ring for handles"
    );

    // Normal compositor path (`selection_on_marks == false`) owns handles on `SelectionLine`
    // and must not dirty the border ring on `marks`.
    let mut normal_drag = dragging.clone();
    let mut normal_release = released.clone();
    normal_drag.selection_on_marks = false;
    normal_release.selection_on_marks = false;
    assert_eq!(
        scene.marks(&normal_drag, &normal_release),
        Changed::Parts(Vec::new()),
        "normal compositor path must not dirty marks when releasing at the same pixel"
    );
}
