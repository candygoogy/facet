//! Pictures and acrylic made before the frame, and first use ahead of time.

use super::*;

/// An empty clip rect used by `prepare_*` passes to warm cached backdrops and shadows
/// without drawing anything visible.
const NOWHERE: RectF = RectF {
    left: 0.0,
    top: 0.0,
    right: 0.0,
    bottom: 0.0,
};

pub(super) fn overlay_under<'a>(
    image: &'a Image,
    view: &'a OverlayView<'_>,
    dim: f32,
    hole: &'a [PointF],
) -> Under<'a> {
    Under {
        image,
        origin: Point {
            x: view.monitor.left,
            y: view.monitor.top,
        },
        backdrop: view.backdrop,
        dim,
        hole,
    }
}

fn with_under(frozen_part: &Image, view: &OverlayView<'_>, f: impl FnOnce(Option<&Under<'_>>)) {
    let hole = Shape::of(view.selection).hole();
    let under = overlay_under(frozen_part, view, view.dim, hole.points());
    f(view.transparency.then_some(&under));
}

/// Warms the mode and More tools menus' blurred backdrops and shadows for the bar of
/// `view`, the Quick markup toolbar's shadows at each width (text tools hidden, off and
/// on), and the magnifier's shadow. Pass the session's active [`RecordAction`] for the
/// wider toolbar in combined capture mode.
///
/// Paints nothing. Call once the overlay shows, on the bar's monitor, with the painter
/// of its window. The toolbar's first frame blurs its backdrop because the area depends
/// on where the selection ends.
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
    with_under(frozen_part, view, |under| {
        let mut picker = crate::controls::color_picker_bar(
            &monitor,
            [0, 0, 0, 0xff],
            crate::controls::ColorFormat::Hex,
            true,
        );
        // Clipped to nothing: the pictures are made, nothing is drawn.
        p.clip(NOWHERE, |p| {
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
            crate::controls::prepare_magnifier(p, monitor.scale_percent, view.dark, view.backdrop);
            // The lens while selecting shows from the opening on (Ctrl held): its shadow.
            crate::controls::prepare_lens(p, monitor.scale_percent, view.dark, view.backdrop);
            // Hints, tooltips, and zone breadcrumbs all share one horizontal 3-slice shadow.
            crate::controls::prepare_hint(p, monitor.scale_percent, view.dark, view.backdrop);
            // The colour picker's bar, with its format menu, over the undimmed screen it shows
            // on: its first frame (entering while the capture bar fades out) then makes nothing.
            picker.menu.open = true;
            let clear = overlay_under(frozen_part, view, 0.0, &[]);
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
        picker.menu.open = false;
        p.clip(RectF::from(grow_px(picker.rect, reach)), |p| {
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
        p.clip(NOWHERE, |p| {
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
    });
}

/// Lean warm-up for the key-opened colour picker (`can_return == false`): prepares only
/// the picker bar's open format menu (over the undimmed screen), the magnifier shadow, and
/// the shared tooltip/hint shadow, skipping Quick markup toolbars, lens, and Back-button bar
/// passes that a direct picker session can never display.
pub fn prepare_picker_overlay(p: &mut Painter<'_>, frozen_part: &Image, view: &OverlayView<'_>) {
    let mut bar = view.bar.clone();
    bar.menu.open = true;
    let clear = overlay_under(frozen_part, view, 0.0, &[]);
    p.clip(NOWHERE, |p| {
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
    let (dark, accent) = (view.dark, view.accent);
    with_under(frozen_part, view, |under| {
        for chip in c.chips {
            p.clip(RectF::from(chip_area(chip)), |p| {
                p.opacity(0.0, |p| {
                    paint_chip_in(p, chip, None, dark, accent, view.backdrop, under, &[]);
                });
            });
        }
    });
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
    with_under(frozen_part, view, |under| {
        p.clip(NOWHERE, |p| {
            for toast in &toasts {
                paint_bar_toast_in(p, toast, view.dark, view.backdrop, under);
            }
        });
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
    with_under(frozen_part, view, |under| {
        p.clip(NOWHERE, |p| {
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
    });
}

/// Paints the capture bar with its menu open, as acrylic, off-screen at `scale_percent` in
/// the `dark` or light theme, so the overlay's first frame on a monitor of that scale does
/// not wait for Direct2D to prepare the effects behind acrylic (measured at 7 to 15 ms the
/// first time, once per blur size), nor its first opening for the bars' shadows
/// ([`prepare_overlay_with`]): `backdrop` (the monitor's window's) keeps them (2026-11-29: about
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
    prepare_overlay_with(&mut p, &image, &view, RecordAction::Hidden);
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
