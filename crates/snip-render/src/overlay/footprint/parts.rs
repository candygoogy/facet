//! Which parts of the window change between two frames.

use super::*;

/// When the parts that changed cover more than this share of the monitor, the whole frame
/// is painted instead, which costs less than many clipped passes.
const WHOLE_SHARE: f64 = 0.5;
/// At most this many parts are painted and presented on their own; more are merged.
pub const MAX_PARTS: usize = 8;
/// Two parts are joined into their bounding box when it adds at most this share of the
/// area they cover ([`merge`]).
const JOIN_WASTE: f64 = 0.25;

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
            for bars in [&before.bars, &now.bars] {
                for (i, slot) in bars.slots.iter().enumerate() {
                    if BAR_SLOT_ACRYLIC[i]
                        && let Some((_, r)) = slot
                    {
                        parts.push(*r);
                    }
                }
            }
            parts.extend(
                before
                    .chips
                    .iter()
                    .chain(&now.chips)
                    .chain(&before.toast)
                    .chain(&now.toast)
                    .chain(&before.notice)
                    .chain(&now.notice)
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
            push_bands(ring_bands(*r, inner_reach, inner_reach), &mut parts);
        }
    }
    drawing_parts(before.drawing.as_ref(), now.drawing.as_ref(), &mut parts);
    text_parts(before.text.as_ref(), now.text.as_ref(), &mut parts);
    text_parts(
        before.text_ghost.as_ref(),
        now.text_ghost.as_ref(),
        &mut parts,
    );
    for (a, b) in [(&before.chips, &now.chips), (&now.chips, &before.chips)] {
        for (i, chip) in a.iter().enumerate() {
            if b.get(i) != Some(chip) {
                parts.push(chip.1);
            }
        }
    }
    if before.outline != now.outline {
        parts.extend(before.outline.iter().chain(&now.outline));
    }
    for (a, b) in [
        (&before.label, &now.label),
        (&before.bar_value, &now.bar_value),
        (&before.magnifier, &now.magnifier),
        (&before.lens, &now.lens),
    ] {
        if a != b {
            parts.extend(a.iter().chain(b).map(|(_, r)| *r));
        }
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
                    parts.extend(grow_px(*rect, glow).bands_around(Some(*rect)));
                }
                Mark::Points(stroke) => parts.push(grow_px(stroke.bounds, glow)),
            }
        }
    }
    if before.exiting_marks_fade != now.exiting_marks_fade {
        for mark in [&before.mark, &now.mark] {
            if let Mark::Rect(rect) = mark {
                push_bands(ring_bands(*rect, reach, inner_reach), &mut parts);
            }
        }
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
                parts.extend(grow_px(*rect, glow).bands_around(Some(*rect)));
            }
        }
    }
    for (a, b) in [(&before.toast, &now.toast), (&before.notice, &now.notice)] {
        if a != b {
            parts.extend(a.iter().chain(b).map(|(_, r)| *r));
        }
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
    parts.retain_mut(|r| {
        r.intersect(&monitor).is_some_and(|c| {
            *r = c;
            true
        })
    });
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
        parts.extend(
            rects
                .clone()
                .flat_map(|r| grow_px(*r, glow).bands_around(Some(*r))),
        );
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

pub(in crate::overlay) fn area(r: &Rect) -> u64 {
    u64::from(r.width()) * u64::from(r.height())
}

fn dirty_parts(dirty: &[Rect], clip: Rect) -> impl Iterator<Item = Rect> + '_ {
    dirty
        .iter()
        .filter_map(move |d| d.intersect(&clip))
        .map(|r| grow_px(r, 1))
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
    // The visual clip hides retained pixels, even after the last stroke is undone.
    if before.clip.is_some() && before.clip != now.clip {
        push_bands(clip_on_mon.bands_around(before.clip), &mut parts);
    }
    match (before.drawing.as_ref(), now.drawing.as_ref()) {
        (None, None) => {}
        (Some(a), Some(b)) => {
            if a.path != b.path {
                parts.push(b.clip);
            } else if a.revision != b.revision {
                match &b.dirty {
                    Some(dirty) => parts.extend(dirty_parts(dirty, b.clip)),
                    None => parts.push(b.clip),
                }
            }
        }
        (None, Some(b)) => {
            if let Some(bounds) = initial_drawing_bounds {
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
                    && a.opacity == b.opacity => {}
            _ => text_parts(a, b, &mut parts),
        }
    }
    parts.retain_mut(|r| {
        r.intersect(&clip_on_mon).is_some_and(|c| {
            *r = c;
            true
        })
    });
    merge(parts)
}

#[test]
fn fading_words_clear_exposed_pixels_after_the_last_stroke_was_undone() {
    let wide = Rect::from_points(Point::default(), Point { x: 799, y: 399 });
    let small = Rect { right: 400, ..wide };
    let words = Recognised {
        lines: vec![snip_text::Line {
            words: vec![snip_text::Word {
                rect: RectF::from(Size { w: 40, h: 16 }),
                ..Default::default()
            }],
        }],
    };
    let text = TextPrint {
        revision: 1,
        clip: small,
        origin: Point::default(),
        selected: None,
        hovered: None,
        lines: SameLines(Arc::new(WordLines::of(&words))),
        opacity: 1.0_f32.to_bits(),
    };
    let before = UnderlayFootprint {
        monitor: wide,
        accent: [0; 4],
        exiting: false,
        clip: Some(small),
        drawing: None,
        text: Some(text.clone()),
        text_ghost: None,
    };
    let now = UnderlayFootprint {
        clip: Some(wide),
        text: None,
        text_ghost: Some(TextPrint { clip: wide, ..text }),
        ..before.clone()
    };
    let parts = underlay_surface_parts(Some(&before), &now, None);
    let exposed = Rect {
        left: small.right,
        ..wide
    };
    assert!(
        parts.iter().any(|r| r.intersect(&exposed) == Some(exposed)),
        "{parts:?}"
    );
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
        Some(snip_draw::Object::Text(t)) => Some(t.edit_bounds().whole_pixels()),
        _ => d
            .caption_frame
            .map(|(frame, _)| frame.edit_bounds().whole_pixels()),
    };
    let mut add = |o: &snip_draw::Object| {
        let r = snip_draw::bounds(o).whole_pixels();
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
            if a.path != b.path {
                parts.push(b.clip);
            } else if a.revision != b.revision {
                match &b.dirty {
                    Some(dirty) => parts.extend(dirty_parts(dirty, b.clip)),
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
        push_bands(hole_change(a.dim_hole, b.dim_hole), parts);
    }
    if a.light_cover != b.light_cover {
        let (ra, rb) = (a.light_cover.map(|(r, _)| r), b.light_cover.map(|(r, _)| r));
        parts.extend(ra);
        parts.extend(rb.filter(|r| Some(*r) != ra));
    }
    if a.frame != b.frame || (look_changed && (a.frame.is_some() || b.frame.is_some())) {
        frame_change(
            a.frame.map(|(r, _)| r),
            b.frame.map(|(r, _)| r),
            out_reach,
            inner_reach,
            parts,
        );
    }
}

/// Adds the parts of the marks layer where a change of the selection from `a` to `b` can
/// change pixels: a freeform shape's marks and painted dim within its bounds; and, under
/// the bars (`bars`: where they paint), wherever the hole changed, as their acrylic shows
/// the picture dimmed around it. Rectangular selection outlines, shadows and handles are
/// owned by the compositor's selection line (`SelectionLine`), and zone lines by `ZoneLine`,
/// so neither dirties rings on the marks layer.
pub(in crate::overlay) fn mark_parts_bands(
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
    for c in hole_change(ha, hb).into_iter().filter(|r| !r.is_empty()) {
        parts.extend(bars.iter().flatten().filter_map(|bar| c.intersect(bar)));
    }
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

/// Bands extending `out_reach` outside and `inner_reach` inside the edge of `r`.
pub(in crate::overlay) fn ring_bands(r: Rect, out_reach: i32, inner_reach: i32) -> [Rect; 4] {
    let o = grow_px(r, out_reach);
    let i = grow_px(r, -inner_reach);
    if i.is_empty() {
        return [o, Rect::default(), Rect::default(), Rect::default()];
    }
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
    ]
}

/// When the open shape `b` is `a` with points added: those points with the last two of
/// `a` (its last segment, whose end becomes a join), what changed. `None` when `b` is not
/// `a` grown, or the change reaches past what `b` keeps of its end.
pub(in crate::overlay) fn grew<'b>(a: &Stroke, b: &'b Stroke) -> Option<&'b [Point]> {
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
pub(in crate::overlay) fn rect_change(a: Rect, b: Rect, reach: i32, parts: &mut Vec<Rect>) {
    push_bands(rect_change_bands(a, b, reach, reach), parts);
}

fn push_bands(bands: [Rect; 4], parts: &mut Vec<Rect>) {
    parts.extend(bands.into_iter().filter(|r| !r.is_empty()));
}

/// Changed bands for an optional filled rectangle (`(a \ b) U (b \ a)`).
fn hole_change(a: Option<Rect>, b: Option<Rect>) -> [Rect; 4] {
    match (a, b) {
        (Some(ra), Some(rb)) if ra != rb => rect_change_bands(ra, rb, 0, 0),
        (Some(r), None) | (None, Some(r)) => [r, Rect::default(), Rect::default(), Rect::default()],
        _ => [Rect::default(); 4],
    }
}

/// Adds changed border-ring bands for an optional rectangle frame (`a` -> `b`).
fn frame_change(
    a: Option<Rect>,
    b: Option<Rect>,
    out_reach: i32,
    inner_reach: i32,
    parts: &mut Vec<Rect>,
) {
    let bands = match (a, b) {
        (Some(ra), Some(rb)) if ra != rb => rect_change_bands(ra, rb, out_reach, inner_reach),
        (Some(r), _) | (None, Some(r)) => ring_bands(r, out_reach, inner_reach),
        (None, None) => return,
    };
    push_bands(bands, parts);
}

/// Changed bands with empty rectangles for unused slots.
fn rect_change_bands(a: Rect, b: Rect, out_reach: i32, inner_reach: i32) -> [Rect; 4] {
    let inner = a
        .intersect(&b)
        .map(|r| grow_px(r, -inner_reach))
        .filter(|r| !r.is_empty());
    let Some(inner) = inner else {
        return [
            grow_px(a, out_reach),
            grow_px(b, out_reach),
            Rect::default(),
            Rect::default(),
        ];
    };
    let o = grow_px(a.union(&b), out_reach);
    [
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
    ]
}

/// `parts` with two joined into their bounding box only when it adds little: at most
/// [`JOIN_WASTE`] of what the two cover. Parts that overlap but would make a much bigger
/// box (a size label inside the selection's corner touches the bands of two edges) stay
/// apart, overlapping: joining them would chain the thin bands along the selection's edges
/// into its whole bounding box. Past [`MAX_PARTS`], the pair whose join adds the least is
/// joined anyway.
pub(in crate::overlay) fn merge(mut parts: Vec<Rect>) -> Vec<Rect> {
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
