//! One filtered copy of the source beneath all annotations. Neither the
//! light positions nor the pointer are part of the filter cache key.
use super::*;
use crate::renderer::Image;
use snip_draw::{Document, Object, frame::protected};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_BORDER_MODE_HARD, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
};

/// A light in picture coordinates and its current opacity.
pub type Aperture = (RectF, f32);

/// Shared by the editor's canvas, its glass and the native output painter.
#[derive(Default)]
pub struct SpotlightLayer {
    input: Option<ID2D1Bitmap1>,
    crop: Rect,
    dim: u8,
    blur: u8,
    protected: Vec<Rect>,
    boxes: Vec<Rect>,
    preview: bool,
    reduction: u32,
    tiles: Vec<Tile>,
}

struct Tile {
    core: Rect,
    source: Rect,
    bitmap: ID2D1Bitmap1,
    shade: Option<ID2D1Effect>,
    // Interpolation must not bring hidden pixels back at the edge of a
    // black box, even inside a bright aperture or during a fade.
    original: Option<ID2D1Bitmap1>,
}

fn bitmap(p: &Painter<'_>, area: Rect) -> windows::core::Result<ID2D1Bitmap1> {
    create_target_bitmap(
        &p.target.res.ctx,
        D2D_SIZE_U {
            width: area.width(),
            height: area.height(),
        },
        DXGI_FORMAT_B8G8R8A8_UNORM,
    )
}

fn viewport(crop: Rect, shown: RectF, canvas: Rect) -> Option<Rect> {
    let sx = (shown.right - shown.left) / crop.width() as f32;
    let sy = (shown.bottom - shown.top) / crop.height() as f32;
    if sx <= 0. || sy <= 0. {
        return None;
    }
    RectF {
        left: crop.left as f32 + (canvas.left as f32 - shown.left) / sx,
        top: crop.top as f32 + (canvas.top as f32 - shown.top) / sy,
        right: crop.left as f32 + (canvas.right as f32 - shown.left) / sx,
        bottom: crop.top as f32 + (canvas.bottom as f32 - shown.top) / sy,
    }
    .grow(1.)
    .whole_pixels()
    .intersect(&crop)
}

// At low zoom work on a smaller masked source, in powers of two so
// adjacent tiles share a sampling grid. Exports always use native pixels.
fn reduced(area: Rect, by: u32) -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: area.width().div_ceil(by) as i32,
        bottom: area.height().div_ceil(by) as i32,
    }
}

fn reduction(area: Rect) -> u32 {
    let mut by = 1u32;
    while u64::from(area.width().div_ceil(by)) * u64::from(area.height().div_ceil(by))
        > 8 * 1024 * 1024
        && by < 16
    {
        by *= 2;
    }
    by
}

fn dim_matrix(ctx: &ID2D1DeviceContext, dim: u8) -> windows::core::Result<ID2D1Effect> {
    let matrix = effect(ctx, &CLSID_D2D1ColorMatrix)?;
    set_dim(&matrix, dim)?;
    Ok(matrix)
}

fn set_dim(matrix: &ID2D1Effect, dim: u8) -> windows::core::Result<()> {
    let k = 1. - f32::from(dim) / 100.;
    let values = [
        k, 0., 0., 0., 0., k, 0., 0., 0., 0., k, 0., 0., 0., 0., 1., 0., 0., 0., 0.,
    ];
    set(
        matrix,
        D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0,
        D2D1_PROPERTY_TYPE_MATRIX_5X4,
        &floats20(&values),
    )
}

impl SpotlightLayer {
    /// Prepare before pushing a frame's corner mask. An output band needs
    /// only its own tiles plus a blur margin inside the visible crop.
    #[allow(
        clippy::too_many_arguments,
        reason = "a picture, its visible extent and its current edit"
    )]
    pub fn prepare(
        &mut self,
        p: &mut Painter<'_>,
        image: &Image,
        doc: &Document,
        crop: Rect,
        area: Rect,
        dim: u8,
        blur: u8,
        draft: Option<&Object>,
    ) {
        self.prepare_input(p, image, doc, crop, area, dim, blur, draft, None, None);
    }

    /// Bound editor textures by the canvas, retaining the crop as the filter boundary.
    #[allow(
        clippy::too_many_arguments,
        reason = "source, viewport and current edit"
    )]
    pub fn prepare_preview(
        &mut self,
        p: &mut Painter<'_>,
        image: &Image,
        doc: &Document,
        crop: Rect,
        (shown, canvas): (RectF, Rect),
        dim: u8,
        blur: u8,
        draft: Option<&Object>,
        hidden: Option<snip_draw::ObjectId>,
    ) {
        let Some(area) = viewport(crop, shown, canvas) else {
            self.tiles.clear();
            return;
        };
        self.prepare_input(
            p,
            image,
            doc,
            crop,
            area,
            dim,
            blur,
            draft,
            hidden,
            Some((shown.right - shown.left) / crop.width() as f32),
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "source, viewport and current edit"
    )]
    fn prepare_input(
        &mut self,
        p: &mut Painter<'_>,
        image: &Image,
        doc: &Document,
        crop: Rect,
        area: Rect,
        dim: u8,
        blur: u8,
        draft: Option<&Object>,
        hidden: Option<snip_draw::ObjectId>,
        preview_scale: Option<f32>,
    ) {
        let visible = || {
            doc.objects()
                .filter(|(id, _)| Some(*id) != hidden)
                .map(|(_, o)| o)
                .chain(draft)
        };
        let masks = || {
            visible()
                .filter_map(protected)
                .filter_map(|r| r.intersect(&crop))
        };
        let boxes = || {
            visible().filter_map(|o| match o {
                Object::Redaction(b) => b.rect.whole_pixels().intersect(&crop),
                _ => None,
            })
        };
        let preview = preview_scale.is_some();
        let reduction = if preview_scale.is_some_and(|zoom| zoom < 1.) {
            reduction(area)
        } else {
            1
        };
        let changed = self.preview != preview
            || self.reduction != reduction
            || self.input.as_ref() != Some(&image.bitmap)
            || self.crop != crop
            || (self.dim != dim && (!preview || self.dim == 0 || dim == 0))
            || self.blur != blur
            || !self.boxes.iter().copied().eq(boxes())
            || (blur != 0 && !self.protected.iter().copied().eq(masks()));
        if changed {
            self.tiles.clear();
            self.preview = preview;
            self.reduction = reduction;
            self.input = Some(image.bitmap.clone());
            self.crop = crop;
            self.dim = dim;
            self.blur = blur;
            self.boxes.clear();
            self.boxes.extend(boxes());
            self.protected.clear();
            if blur != 0 {
                self.protected.extend(masks());
            }
        }
        self.tiles
            .retain(|tile| tile.core.intersect(&area).is_some());
        if self.dim != dim {
            self.dim = dim;
            for tile in &self.tiles {
                if let Some(matrix) = &tile.shade
                    && let Err(e) = set_dim(matrix, dim).and_then(|()| {
                        if self.blur == 0 {
                            return Ok(());
                        }
                        render_effect(
                            p,
                            &tile.bitmap,
                            matrix,
                            reduced(tile.source, self.reduction),
                        )
                    })
                {
                    self.input = None;
                    p.fail(win("render: Spotlight dim")(e));
                    return;
                }
            }
        }
        let side = if preview { 1024 } else { 4096 };
        let start = |at: i32, from: i32| from + (at - from).max(0) / side * side;
        for top in (start(area.top, crop.top)..area.bottom.min(crop.bottom)).step_by(side as usize)
        {
            for left in
                (start(area.left, crop.left)..area.right.min(crop.right)).step_by(side as usize)
            {
                let core = Rect {
                    left,
                    top,
                    right: (left + side).min(crop.right),
                    bottom: (top + side).min(crop.bottom),
                };
                if core.intersect(&area).is_none()
                    || self.tiles.iter().any(|tile| tile.core == core)
                {
                    continue;
                }
                match self.build(p, image, core) {
                    Ok(tile) => self.tiles.push(tile),
                    Err(e) => {
                        p.fail(win("render: Spotlight")(e));
                        self.input = None;
                        return;
                    }
                }
            }
        }
    }

    fn build(&self, p: &mut Painter<'_>, image: &Image, core: Rect) -> windows::core::Result<Tile> {
        let margin = if self.preview || self.blur > 0 || !self.boxes.is_empty() || self.dim == 0 {
            64
        } else {
            4
        };
        let source = Rect {
            left: core.left - margin,
            top: core.top - margin,
            right: core.right + margin,
            bottom: core.bottom + margin,
        }
        .intersect(&self.crop)
        .ok_or(E_UNEXPECTED)?;
        let origin = Point {
            x: source.left,
            y: source.top,
        };
        // A physically cropped surface also keeps resampling kernels from
        // reaching pixels on the discarded side of a crop.
        let crop_edge = self.crop
            != Rect {
                left: 0,
                top: 0,
                right: image.size().w as i32,
                bottom: image.size().h as i32,
            };
        let copy = |p: &mut Painter<'_>, masks: &[Rect]| -> windows::core::Result<ID2D1Bitmap1> {
            if self.reduction > 1 && masks.is_empty() && !crop_edge {
                let area = reduced(source, self.reduction);
                let small = bitmap(p, area)?;
                if !p.offscreen(&small, Point::default(), |p| {
                    p.bitmap(image, source, area.into())
                }) {
                    return Err(E_UNEXPECTED.into());
                }
                return Ok(small);
            }
            let raw = bitmap(p, source)?;
            if !p.offscreen(&raw, origin, |p| {
                p.bitmap(image, source, source.into());
                // Before the filter, replace every protected pixel, including
                // the feather. The real privacy edits draw in order later.
                for mask in masks {
                    if let Some(area) = mask.intersect(&source) {
                        p.fill_rect(area.into(), [0, 0, 0, 255]);
                    }
                }
            }) {
                return Err(E_UNEXPECTED.into());
            }
            if self.reduction == 1 {
                return Ok(raw);
            }
            let small = bitmap(p, reduced(source, self.reduction))?;
            let dest = rect(reduced(source, self.reduction).into());
            if !p.paint_bitmap(&small, Point::default(), |ctx| {
                // SAFETY: the source has been detached and masked, on this device.
                unsafe {
                    ctx.DrawBitmap(
                        &raw,
                        Some(&dest),
                        1.,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    );
                }
            }) {
                return Err(E_UNEXPECTED.into());
            }
            Ok(small)
        };
        let original = (self.preview && (crop_edge || !self.boxes.is_empty()))
            .then(|| copy(p, &self.boxes))
            .transpose()?;
        if self.dim == 0
            && self.blur == 0
            && let Some(bitmap) = original
        {
            return Ok(Tile {
                core,
                source,
                bitmap,
                original: None,
                shade: None,
            });
        }
        let direct = !self.preview && self.blur == 0 && !image.is_tiled() && self.boxes.is_empty();
        let raw = if direct {
            image.bitmap.clone()
        } else if self.blur == 0
            && let Some(raw) = &original
        {
            raw.clone()
        } else {
            copy(
                p,
                if self.blur == 0 {
                    &self.boxes
                } else {
                    &self.protected
                },
            )?
        };
        let ctx = &p.target.res.ctx;
        let matrix = dim_matrix(ctx, self.dim)?;
        let mut read = reduced(source, self.reduction);
        if self.blur != 0 {
            let blur = effect(ctx, &CLSID_D2D1GaussianBlur)?;
            set_float(
                &blur,
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0,
                f32::from(self.blur) * 0.12 / self.reduction as f32,
            )?;
            set_enum(
                &blur,
                D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0,
                D2D1_BORDER_MODE_HARD.0,
            )?;
            // SAFETY: all inputs and effects belong to this drawing device.
            unsafe {
                blur.SetInput(0, &raw, false);
                matrix.SetInput(0, &blur.GetOutput()?, false);
            }
        } else {
            if direct {
                read = source;
            }
            // SAFETY: a bitmap of the same device, no longer a target.
            unsafe {
                matrix.SetInput(0, &raw, false);
            }
        }
        // A colour-only preview can shade at draw time. Keep a blur and
        // its colour matrix connected so there is no extra 8-bit rounding.
        let bitmap = if self.preview && self.blur == 0 {
            raw
        } else {
            let surface = bitmap(p, read)?;
            render_effect(p, &surface, &matrix, read)?;
            surface
        };
        Ok(Tile {
            core,
            source,
            bitmap,
            original,
            shade: self.preview.then_some(matrix),
        })
    }

    /// The complement of the union, painted once. No even-odd cancellation,
    /// including when two lights cross during a fade. Draw the original only
    /// where visible, so a translucent pixel is never doubled at rest.
    pub fn paint(
        &self,
        p: &mut Painter<'_>,
        image: &Image,
        part: Rect,
        shown: RectF,
        lights: &[Aperture],
        veil: f32,
    ) {
        let sx = (shown.right - shown.left) / part.width() as f32;
        let sy = (shown.bottom - shown.top) / part.height() as f32;
        let map = |r: RectF| RectF {
            left: shown.left + (r.left - part.left as f32) * sx,
            right: shown.left + (r.right - part.left as f32) * sx,
            top: shown.top + (r.top - part.top as f32) * sy,
            bottom: shown.top + (r.bottom - part.top as f32) * sy,
        };
        let mode = if sx == 1. && sy == 1. {
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else {
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
        };
        let paint = |p: &mut Painter<'_>, cell: RectF, alpha: f32| {
            p.clip(map(cell), |p| {
                if alpha < 1. && self.tiles.first().is_none_or(|t| t.original.is_none()) {
                    p.bitmap(image, part, shown);
                }
                for tile in &self.tiles {
                    let Some(core) = tile.core.intersect(&part) else {
                        continue;
                    };
                    if core.intersect(&cell.whole_pixels()).is_none() {
                        continue;
                    }
                    p.clip(map(core.into()), |p| {
                        tile.paint(p, map(tile.source.into()), mode, map(cell), alpha, self);
                    });
                }
            })
        };
        slices(part.into(), lights, veil, &mut |cell, alpha| {
            paint(p, cell, alpha)
        });
    }
}

fn render_effect(
    p: &mut Painter<'_>,
    surface: &ID2D1Bitmap1,
    matrix: &ID2D1Effect,
    read: Rect,
) -> windows::core::Result<()> {
    // SAFETY: the connected graph lives until drawing completes.
    let result = unsafe { matrix.GetOutput()? };
    if !p.paint_bitmap(surface, Point::default(), |ctx| {
        draw_part(
            ctx,
            &result,
            rect(read.into()),
            D2D1_COMPOSITE_MODE_SOURCE_COPY,
            (0., 0.),
        );
    }) {
        return Err(E_UNEXPECTED.into());
    }
    Ok(())
}

impl Tile {
    fn paint(
        &self,
        p: &mut Painter<'_>,
        dest: RectF,
        mode: D2D1_INTERPOLATION_MODE,
        cell: RectF,
        alpha: f32,
        layer: &SpotlightLayer,
    ) {
        let dest = rect(dest);
        if alpha < 1.
            && let Some(base) = &self.original
        {
            // SAFETY: prepared bitmap of this device between BeginDraw and EndDraw.
            unsafe {
                p.target
                    .res
                    .ctx
                    .DrawBitmap(base, Some(&dest), 1., mode, None, None);
            }
        }
        if alpha <= 0. {
            return;
        }
        if layer.blur == 0
            && let Some(matrix) = &self.shade
        {
            // SAFETY: this tile's source and matrix are still alive.
            let result = match unsafe { matrix.GetOutput() } {
                Ok(image) => image,
                Err(e) => {
                    p.fail(win("render: Spotlight preview")(e));
                    return;
                }
            };
            let size = reduced(self.source, layer.reduction);
            let draw = |p: &mut Painter<'_>| {
                let old = p.transform;
                let mut m = old;
                m[0] *= (dest.right - dest.left) / size.width() as f32;
                m[3] *= (dest.bottom - dest.top) / size.height() as f32;
                m[4] += dest.left * old[0];
                m[5] += dest.top * old[3];
                p.set_transform(m);
                // SAFETY: prepared effect output of the current device.
                unsafe {
                    p.target.res.ctx.DrawImage(
                        &result,
                        None,
                        None,
                        mode,
                        D2D1_COMPOSITE_MODE_SOURCE_OVER,
                    );
                }
                p.set_transform(old);
            };
            if alpha >= 1. {
                draw(p)
            } else {
                p.opacity_within(cell, alpha, draw)
            }
        } else {
            // SAFETY: a prepared native output or plain masked tile of this device.
            unsafe {
                p.target
                    .res
                    .ctx
                    .DrawBitmap(&self.bitmap, Some(&dest), alpha, mode, None, None);
            }
        }
    }
}

// Split only the piece intersecting the next light. Largest opacity
// wins in an overlap, also for an interrupted add or removal.
fn slices(area: RectF, lights: &[Aperture], alpha: f32, paint: &mut impl FnMut(RectF, f32)) {
    let Some((&(r, strength), rest)) = lights.split_first().filter(|_| alpha > 0.) else {
        return paint(area, alpha);
    };
    let middle = RectF {
        left: area.left.max(r.left),
        right: area.right.min(r.right),
        top: area.top.max(r.top),
        bottom: area.bottom.min(r.bottom),
    };
    if middle.left >= middle.right || middle.top >= middle.bottom || strength <= 0. {
        return slices(area, rest, alpha, paint);
    }
    let band = RectF {
        top: middle.top,
        bottom: middle.bottom,
        ..area
    };
    for piece in [
        RectF {
            bottom: middle.top,
            ..area
        },
        RectF {
            top: middle.bottom,
            ..area
        },
        RectF {
            right: middle.left,
            ..band
        },
        RectF {
            left: middle.right,
            ..band
        },
    ] {
        if piece.left < piece.right && piece.top < piece.bottom {
            slices(piece, rest, alpha, paint);
        }
    }
    slices(middle, rest, alpha.min(1. - strength), paint);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Backend, Renderer};
    use snip_geometry::Bitmap;
    use std::sync::Arc;

    #[test]
    fn preview_touches_visible_tiles_and_reuses_them_across_dim_changes() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 256, h: 33000 };
        let crop = Rect {
            left: 0,
            top: 0,
            right: 256,
            bottom: 33000,
        };
        let visible = Rect {
            bottom: 720,
            ..crop
        };
        let mut src = Bitmap::new(size);
        for px in src.bgra.as_chunks_mut::<4>().0 {
            *px = [0, 0, 255, 255];
        }
        let image = renderer.image_of(&Arc::new(src)).unwrap();
        let mut target = renderer.offscreen(visible.size()).unwrap();
        let doc = Document::new(size);
        let mut layer = SpotlightLayer::default();
        for blur in [0, 10] {
            let mut first = None;
            for dim in [60, 80] {
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                layer.prepare_preview(
                    &mut p,
                    &image,
                    &doc,
                    crop,
                    (crop.into(), visible),
                    dim,
                    blur,
                    None,
                    None,
                );
                assert_eq!(layer.tiles.len(), 1);
                assert_eq!(image.tiles_made(), 1);
                assert_eq!(layer.tiles[0].source.bottom, 1088);
                let current = layer.tiles[0].bitmap.clone();
                assert_eq!(first.get_or_insert(current.clone()), &current);
                layer.paint(&mut p, &image, crop, crop.into(), &[], 1.);
                p.finish().unwrap();
                assert_eq!(
                    target.read_back().unwrap().pixel(90, 60),
                    Some([0, 0, if dim == 60 { 102 } else { 51 }, 255])
                );
            }
        }
        let mut p = target.begin().unwrap();
        // A pan within one new source tile, then across its edge at 20,544.
        for (start, count) in [(18000, 2), (20000, 3)] {
            let shifted = RectF::from(crop.translate(0, -start));
            layer.prepare_preview(
                &mut p,
                &image,
                &doc,
                crop,
                (shifted, visible),
                60,
                10,
                None,
                None,
            );
            assert!(layer.tiles.iter().all(|t| t.core.top >= start - 1024));
            assert_eq!(image.tiles_made(), count);
        }
        p.finish().unwrap();
    }

    #[test]
    fn native_preview_matches_unmasked_output() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 273, h: 153 };
        let crop = Rect {
            left: 0,
            top: 0,
            right: 273,
            bottom: 153,
        };
        let doc = Document::new(size);
        let mut src = Bitmap::new(size);
        for (i, p) in src.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [(i * 11) as u8, (i / 17) as u8, (i * 83) as u8, 255];
        }
        let image = r.image(&src).unwrap();
        for blur in [0, 10, 100] {
            let [a, b] = [false, true].map(|preview| {
                let mut target = r.offscreen(size).unwrap();
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                let mut layer = SpotlightLayer::default();
                if preview {
                    layer.prepare_preview(
                        &mut p,
                        &image,
                        &doc,
                        crop,
                        (crop.into(), crop),
                        61,
                        blur,
                        None,
                        None,
                    );
                } else {
                    layer.prepare(&mut p, &image, &doc, crop, crop, 61, blur, None);
                }
                layer.paint(&mut p, &image, crop, crop.into(), &[], 1.);
                p.finish().unwrap();
                target.read_back().unwrap()
            });
            assert_eq!(
                a.bgra.iter().zip(&b.bgra).filter(|(x, y)| x != y).count(),
                0,
                "blur {blur}"
            );
        }
    }

    #[test]
    fn a_low_zoom_preview_has_a_fixed_effect_budget() {
        let crop = Rect {
            left: 31,
            top: 120,
            right: 17031,
            bottom: 30120,
        };
        let canvas = Rect {
            left: 0,
            top: 40,
            right: 1440,
            bottom: 800,
        };
        let shown = RectF {
            left: 0.,
            top: -1000.,
            right: 1700.,
            bottom: 2000.,
        };
        let area = viewport(crop, shown, canvas).unwrap();
        let approx = reduced(area, reduction(area));
        assert!(approx.width() * approx.height() <= 8 * 1024 * 1024);
        assert!(area.top > 10000 && area.bottom < 19000);
        assert!(viewport(crop, shown, canvas.translate(2000, 0)).is_none());
    }
}
