//! Quick markup drawn into the picture, or the picture withheld.

use super::*;

/// Whether `o` hides what lies under it: a blur, a redaction, a filled shape, a solid line.
fn hides_part(o: &snip_draw::Object) -> bool {
    match o {
        snip_draw::Object::Blur(_) | snip_draw::Object::Redaction(_) => true,
        snip_draw::Object::Shape(s) if s.fill.is_some() => true,
        _ => snip_draw::solid_line(o),
    }
}

/// The areas that `o` hides. Of a rectangle or oval without a fill only the outline, so what
/// it points at stays to be seen.
fn hidden_areas(o: &snip_draw::Object) -> Vec<snip_geometry::RectF> {
    match o {
        _ if hides_part(o) => vec![snip_draw::bounds(o)],
        snip_draw::Object::Shape(s) if s.outline.a == 255 => {
            let corners = s.corners();
            let centre = s.centre();
            let (rx, ry) = ((s.a.x - s.b.x).abs() / 2.0, (s.a.y - s.b.y).abs() / 2.0);
            // Squares a pixel apart or less, each wide enough for a turned sharp corner.
            let steps = ((rx + ry) * 2.0).ceil().max(1.0) as usize;
            let half = s.width * std::f32::consts::FRAC_1_SQRT_2 + 1.0;
            (0..4 * steps)
                .map(|i| {
                    let part = (i % steps) as f32 / steps as f32;
                    let p = if s.kind == snip_draw::ShapeKind::Oval {
                        let (sin, cos) =
                            (std::f32::consts::TAU * i as f32 / (4 * steps) as f32).sin_cos();
                        let p = snip_geometry::PointF {
                            x: centre.x + rx * cos,
                            y: centre.y + ry * sin,
                        };
                        snip_draw::rotate_about(p, centre, s.angle)
                    } else {
                        let (a, b) = (corners[i / steps], corners[(i / steps + 1) % 4]);
                        snip_geometry::PointF {
                            x: a.x + (b.x - a.x) * part,
                            y: a.y + (b.y - a.y) * part,
                        }
                    };
                    snip_geometry::RectF {
                        left: p.x - half,
                        top: p.y - half,
                        right: p.x + half,
                        bottom: p.y + half,
                    }
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// What a capture with a drawing delivers, once the drawing was painted in or not.
#[derive(Debug)]
pub(super) enum DrawingOutcome {
    /// This picture goes to the clipboard and the file.
    Deliver(Bitmap),
    /// Nothing goes out: the drawing could not be painted into `plain`.
    Withhold { plain: Bitmap, error: WinError },
}

/// The rule for a drawing `flattened` into the picture or not: a picture never goes out
/// without its drawing. It may show what the user covered, and would count as the copy they
/// asked for.
fn drawing_outcome(flattened: Result<Bitmap, WinError>, plain: Bitmap) -> DrawingOutcome {
    match flattened {
        Ok(flat) => DrawingOutcome::Deliver(flat),
        Err(error) => DrawingOutcome::Withhold { plain, error },
    }
}

pub(super) fn frozen_images(
    renderer: &Renderer,
    frozen: &Frozen,
    bounds: Rect,
    stop_on_error: bool,
) -> Result<Vec<(snip_render::Image, Point)>, WinError> {
    let mut images = Vec::new();
    let mut failed = None;
    for m in frozen.layout().monitors() {
        if let (Some(_), Some(texture)) = (m.bounds.intersect(&bounds), frozen.texture(m.id)) {
            match renderer.texture_image(texture) {
                Ok(image) => images.push((
                    image,
                    Point {
                        x: m.bounds.left,
                        y: m.bounds.top,
                    },
                )),
                Err(e) if stop_on_error => return Err(e),
                Err(e) => failed = Some(e),
            }
        }
    }
    failed.map_or(Ok(images), Err)
}

/// Quick markup's drawing `doc` painted into `region` of `frozen` on the graphics card,
/// straight from the frozen monitors' textures, starting an asynchronous read-back so the UI
/// thread never stalls the overlay's exit fade waiting for the GPU copy.
pub(super) fn start_flatten_frozen(
    r: &Renderer,
    frozen: &Frozen,
    doc: &Document,
    region: &Region,
) -> Result<Flattening, WinError> {
    let images = frozen_images(r, frozen, region.bounds(), true)?;
    let parts: Vec<_> = images.iter().map(|(image, at)| (image, *at)).collect();
    start_flatten_parts(r, &parts, doc, region, None)
}

#[cfg(test)]
pub(super) fn flatten_frozen(
    r: &Renderer,
    frozen: &Frozen,
    doc: &Document,
    region: &Region,
) -> Result<Picture, WinError> {
    let mut work = start_flatten_frozen(r, frozen, doc, region)?;
    let bitmap = work
        .wait()?
        .unwrap_or_else(|| Bitmap::new(region.bounds().size()));
    let all_black = snip_capture::is_all_black(&bitmap);
    Ok(Picture { bitmap, all_black })
}

/// `plain` (whose top-left pixel is `origin` in the drawing's coordinates) with what the
/// drawing hides covered in solid grey, on the processor: the corner card's picture of a
/// capture that was withheld.
pub(super) fn masked(mut plain: Bitmap, doc: &Document, origin: Point) -> Bitmap {
    const GREY: [u8; 4] = [0x80, 0x80, 0x80, 0xff];
    let (w, h) = (plain.size.w as i64, plain.size.h as i64);
    for r in doc.objects().flat_map(|(_, o)| hidden_areas(o)) {
        let span = |from: f32, to: f32, at: i32, most: i64| {
            let a = ((f64::from(from) - f64::from(at)).floor() as i64).clamp(0, most);
            let b = ((f64::from(to) - f64::from(at)).ceil() as i64).clamp(0, most);
            (a as usize, b as usize)
        };
        let (x0, x1) = span(r.left, r.right, origin.x, w);
        let (y0, y1) = span(r.top, r.bottom, origin.y, h);
        let row = w as usize * 4;
        for y in y0..y1 {
            if let Some(line) = plain.bgra.get_mut(y * row + x0 * 4..y * row + x1 * 4) {
                for px in line.as_chunks_mut::<4>().0 {
                    *px = GREY;
                }
            }
        }
    }
    plain
}

impl App {
    /// `bitmap`, read back for `region` (whose bounds are `bounds`), with Quick markup's
    /// drawing painted in and cut to the region. If that fails the device is recovered and
    /// the painting tried once more, and if that fails too nothing goes out
    /// ([`drawing_outcome`]).
    pub(super) fn with_drawing(
        &mut self,
        bitmap: Bitmap,
        doc: &Document,
        region: &Region,
        bounds: Rect,
    ) -> DrawingOutcome {
        let origin = Point {
            x: bounds.left,
            y: bounds.top,
        };
        let started = Instant::now();
        let no_renderer = || {
            WinError::new(
                "capture: no renderer for the drawing",
                windows::Win32::Foundation::E_FAIL.0,
            )
        };
        let mut result = match &self.overlay {
            Some(overlay) => flatten(&overlay.renderer(), &bitmap, doc, origin, region),
            None => Err(no_renderer()),
        };
        if let Err(e) = &result
            && let Some(overlay) = self.overlay.as_mut()
        {
            warn!("capture: cannot paint the drawing into the picture, trying again: {e}");
            result = overlay
                .device()
                .and_then(|_| flatten(&overlay.renderer(), &bitmap, doc, origin, region));
        }
        match &result {
            Ok(_) => info!(
                objects = doc.objects().count(),
                ms = ms_since(started),
                "capture: drawing flattened"
            ),
            Err(e) => error!(
                "capture: cannot paint the drawing into the picture; nothing is copied or \
                 saved: {e}"
            ),
        }
        drawing_outcome(result, bitmap)
    }
}
