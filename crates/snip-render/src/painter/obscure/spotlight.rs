//! One filtered copy of the source beneath all annotations. Neither the
//! light positions nor the pointer are part of the filter cache key.
use super::super::rounded;
use super::*;
use crate::renderer::Image;
use snip_draw::{Document, Object, frame::protected};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_BORDER_MODE_HARD, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_OPTIMIZATION_QUALITY, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_FILL_MODE_WINDING, D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER,
    ID2D1Geometry,
};

/// A light in picture coordinates and its current opacity.
pub type Aperture = (RectF, f32);

/// Shared by the editor's canvas, its glass and the native output painter.
#[derive(Default)]
pub struct SpotlightLayer {
    input: Option<ID2D1Bitmap1>,
    crop: Rect,
    radius: f32,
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
    // Feeds the shade of a blurred preview from the masked source.
    soft: Option<ID2D1Effect>,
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
    set_dim(&matrix, f32::from(dim))?;
    Ok(matrix)
}

fn set_dim(matrix: &ID2D1Effect, dim: f32) -> windows::core::Result<()> {
    let k = 1. - dim / 100.;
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
        self.discard_failed(p);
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
        self.discard_failed(p);
    }

    /// Keep no tile of a frame that failed. A picture part that could not be
    /// loaded is only recorded on the painter and leaves its tile unpainted.
    fn discard_failed(&mut self, p: &Painter<'_>) {
        if p.error.is_some() {
            self.input = None;
        }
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
        self.radius = doc.light_radius();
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
            || (self.blur != blur && (!preview || self.blur == 0 || blur == 0))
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
        let retained = self.tiles.len();
        let (dim_changed, blur_changed) = (self.dim != dim, self.blur != blur);
        if dim_changed || blur_changed {
            self.dim = dim;
            self.blur = blur;
            for tile in &self.tiles {
                if let Err(e) = self.retouch(p, tile, dim_changed, blur_changed) {
                    p.fail(win("render: Spotlight strength")(e));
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
                        return;
                    }
                }
            }
        }
        if let Some(scale) = preview_scale
            && (dim_changed || blur_changed || self.tiles.len() != retained)
            && let Err(e) = self.finish_preview(p, retained, scale)
        {
            p.fail(win("render: Spotlight preview")(e));
        }
    }

    fn finish_preview(
        &self,
        p: &mut Painter<'_>,
        retained: usize,
        scale: f32,
    ) -> windows::core::Result<()> {
        // Direct2D can sample a small target's previous contents (the clear)
        // when a filter reads it in the same batch. Finish all new sources
        // together before blur or draw-time dimming. Kept tiles are ready.
        let fresh = &self.tiles[retained..];
        if !fresh.is_empty() {
            finish_batch(p)?;
            if self.blur != 0 {
                for tile in fresh {
                    self.retouch(p, tile, false, false)?;
                }
            }
        }
        // High-quality scaling must likewise see the finished blur.
        if self.blur != 0 && scale != 1. {
            finish_batch(p)?;
        }
        Ok(())
    }

    /// Render a preview tile from its masked source, updating changed strengths.
    fn retouch(
        &self,
        p: &mut Painter<'_>,
        tile: &Tile,
        dim: bool,
        blur: bool,
    ) -> windows::core::Result<()> {
        let Some(matrix) = &tile.shade else {
            return Ok(());
        };
        if dim {
            set_dim(matrix, f32::from(self.dim))?;
        }
        if blur && let Some(soft) = &tile.soft {
            self.set_blur(soft)?;
        }
        if self.blur == 0 {
            return Ok(());
        }
        let area = reduced(tile.source, self.reduction);
        render_effect(p, &tile.bitmap, matrix, area)
    }

    fn set_blur(&self, soft: &ID2D1Effect) -> windows::core::Result<()> {
        let sigma = f32::from(self.blur) * 0.12 / self.reduction as f32;
        // From Blur 84 (sigma >= 10) the balanced filter loses a one-pixel
        // axis. Quality avoids that pre-scaling on both hardware and WARP.
        if self.crop.width().min(self.crop.height()) == 1 {
            let mode = if sigma >= 10. {
                D2D1_GAUSSIANBLUR_OPTIMIZATION_QUALITY
            } else {
                D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED
            };
            set_enum(soft, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0, mode.0)?;
        }
        set_float(soft, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0, sigma)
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
            // The cubic reduction is itself a filter. It must see the
            // completed crop and masks before this temporary surface goes.
            finish_batch(p)?;
            let small = bitmap(p, reduced(source, self.reduction))?;
            let dest = rect(reduced(source, self.reduction).into());
            p.filtered = true;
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
                soft: None,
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
        let mut soft = None;
        if self.blur != 0 {
            let blur = effect(ctx, &CLSID_D2D1GaussianBlur)?;
            self.set_blur(&blur)?;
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
            soft = self.preview.then_some(blur);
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
            // Preview sources stay in the graph until finish_preview.
            // Native output consumes one full-resolution tile at a time.
            if !self.preview {
                render_effect(p, &surface, &matrix, read)?;
            }
            surface
        };
        Ok(Tile {
            core,
            source,
            bitmap,
            original,
            shade: self.preview.then_some(matrix),
            soft,
        })
    }

    /// Keep a tiny or moving light inside its exact picking rectangle.
    pub fn radius(r: RectF, wanted: f32) -> f32 {
        wanted
            .min(0.5 * (r.right - r.left).min(r.bottom - r.top))
            .max(0.)
    }

    // During a dim-only preview the colour matrix already draws the
    // original with the right brightness, including intermediate levels.
    fn needs_original(&self, alpha: f32) -> bool {
        alpha < 1. && (alpha <= 0. || !self.preview || self.blur != 0)
    }

    /// The filtered background and a single mask for all lights of equal strength.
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
                let plain = self.tiles.first().is_none_or(|t| t.original.is_none());
                if plain && self.needs_original(alpha) {
                    p.bitmap(image, part, shown);
                    if alpha <= 0. {
                        return;
                    }
                }
                for tile in &self.tiles {
                    let Some(core) = tile.core.intersect(&part) else {
                        continue;
                    };
                    if core.intersect(&cell.whole_pixels()).is_none() {
                        continue;
                    }
                    p.clip(map(core.into()), |p| {
                        tile.paint(p, map(tile.source.into()), mode, alpha, self);
                    });
                }
            })
        };
        let lights = lights
            .iter()
            .copied()
            .filter(|&(_, strength)| strength > 1. - veil);
        let Some(bounds) = lights
            .clone()
            .filter_map(|(r, _)| r.whole_pixels().intersect(&part))
            .reduce(|a, b| a.union(&b))
        else {
            return paint(p, part.into(), veil);
        };
        let radius = self.radius * sx.min(sy);
        let draw = |p: &mut Painter<'_>, cell| {
            paint(p, cell, veil);
            // Grow the brightness in steps, always taking the union of lights
            // that reach this step. Crossing fades keep the stronger value.
            let mut remaining = veil;
            while let Some(next) = lights
                .clone()
                .map(|(_, s)| 1. - s)
                .filter(|&v| v < remaining)
                .max_by(f32::total_cmp)
            {
                let group = lights
                    .clone()
                    .filter(|&(_, s)| 1. - s <= next)
                    .map(|(r, _)| map(r));
                Self::light_mask(p, group, radius, |p| paint(p, cell, next));
                remaining = next;
            }
        };
        if !self.preview {
            // Native output starts clear.
            return draw(p, part.into());
        }
        // Isolate COPY from the canvas or Frame behind transparent artwork.
        // Leave the four bands outside the lights out of that layer.
        let band = Rect {
            top: bounds.top,
            bottom: bounds.bottom,
            ..part
        };
        for r in [
            Rect {
                bottom: bounds.top,
                ..part
            },
            Rect {
                top: bounds.bottom,
                ..part
            },
            Rect {
                right: bounds.left,
                ..band
            },
            Rect {
                left: bounds.right,
                ..band
            },
        ] {
            if !r.is_empty() {
                paint(p, r.into(), veil);
            }
        }
        let cell = RectF::from(bounds);
        p.clip(map(cell), |p| {
            // The aliased clip assigns each pixel to one band or this layer.
            // Fractional layer bounds would attenuate its last row or column.
            p.opacity_within(map(cell).whole_pixels().into(), 1., |p| draw(p, cell))
        });
    }

    pub(crate) fn light_mask(
        p: &mut Painter<'_>,
        mut rects: impl Iterator<Item = RectF> + Clone,
        radius: f32,
        paint: impl FnOnce(&mut Painter<'_>),
    ) {
        let Some(first) = rects.next() else { return };
        // A coincident light should use the exact same edge coverage.
        let rects = rects.filter(|r| *r != first);
        let union = if rects.clone().next().is_some() {
            let all = std::iter::once(first).chain(rects);
            let bounds = all.clone().reduce(|a, b| a.union(&b)).unwrap_or(first);
            let factory = &p.target.res.factory;
            let build = || -> windows::core::Result<ID2D1Geometry> {
                let mut shapes = Vec::new();
                for r in all.clone() {
                    let radius = SpotlightLayer::radius(r, radius);
                    // SAFETY: the factory owns all component geometries.
                    unsafe {
                        shapes.push(Some(
                            factory
                                .CreateRoundedRectangleGeometry(&rounded(r, radius))?
                                .into(),
                        ));
                    }
                    // A corner shared with the next light is not an outside
                    // corner. Keep its square in the same winding mask.
                    for (x, dx) in [(r.left, radius), (r.right, -radius)] {
                        for (y, dy) in [(r.top, radius), (r.bottom, -radius)] {
                            if all.clone().any(|other| {
                                other.left <= x
                                    && x <= other.right
                                    && other.top <= y
                                    && y <= other.bottom
                                    && (x - dx >= other.left && x - dx <= other.right
                                        || y - dy >= other.top && y - dy <= other.bottom)
                            }) {
                                let corner = RectF {
                                    left: x.min(x + dx),
                                    right: x.max(x + dx),
                                    top: y.min(y + dy),
                                    bottom: y.max(y + dy),
                                };
                                // SAFETY: the square lies inside this light.
                                unsafe {
                                    shapes.push(Some(
                                        factory.CreateRectangleGeometry(&rect(corner))?.into(),
                                    ));
                                }
                            }
                        }
                    }
                }
                // All contours wind the same way, so overlaps stay filled.
                // SAFETY: shapes remain live until the group retains them.
                unsafe {
                    factory
                        .CreateGeometryGroup(D2D1_FILL_MODE_WINDING, &shapes)?
                        .cast()
                }
            };
            match build() {
                Ok(shape) => Some((bounds, shape)),
                Err(e) => return p.fail(win("render: Spotlight union")(e)),
            }
        } else {
            None
        };
        // COPY interpolates premultiplied colour and alpha at the mask edge.
        // Source-over would make translucent pixels more opaque.
        // SAFETY: restore the same device context after popping the mask.
        let old = unsafe {
            let ctx = &p.target.res.ctx;
            let old = ctx.GetPrimitiveBlend();
            ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            old
        };
        let inside = |p: &mut Painter<'_>| {
            // Only the mask blend replaces pixels.
            // SAFETY: the two changes are local to the pushed layer.
            unsafe {
                p.target
                    .res
                    .ctx
                    .SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER)
            };
            paint(p);
            // SAFETY: restore the blend used when pushing this layer.
            unsafe {
                p.target
                    .res
                    .ctx
                    .SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY)
            };
        };
        if let Some((bounds, shape)) = union {
            p.clip_geometry(bounds, shape, (0., 0.), 1., None, inside);
        } else {
            p.clip_round_rect(first, SpotlightLayer::radius(first, radius), inside);
        }
        // SAFETY: paired with the change above, even when painting recorded an error.
        unsafe { p.target.res.ctx.SetPrimitiveBlend(old) };
    }
}

fn finish_batch(p: &Painter<'_>) -> windows::core::Result<()> {
    // SAFETY: drawing is active and the tile targets have been detached.
    unsafe { p.target.res.ctx.Flush(None, None) }
}

fn render_effect(
    p: &mut Painter<'_>,
    surface: &ID2D1Bitmap1,
    matrix: &ID2D1Effect,
    read: Rect,
) -> windows::core::Result<()> {
    // SAFETY: the connected graph lives until drawing completes.
    let result = unsafe { matrix.GetOutput()? };
    p.filtered = true;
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
        alpha: f32,
        layer: &SpotlightLayer,
    ) {
        let dest = rect(dest);
        // Scaled or shaded, it waits in the batch: a pixelation comes after.
        p.filtered = true;
        if layer.needs_original(alpha)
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
            // Fade the dim amount in one pass. Drawing the filtered image
            // over its original would increase alpha on translucent artwork.
            let dim = f32::from(layer.dim);
            if alpha < 1.
                && let Err(e) = set_dim(matrix, dim * alpha)
            {
                return p.fail(win("render: Spotlight fade")(e));
            }
            draw(p);
            if alpha < 1.
                && let Err(e) = set_dim(matrix, dim)
            {
                p.fail(win("render: Spotlight fade")(e));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Backend, Renderer};
    use snip_geometry::Bitmap;
    use std::sync::Arc;

    #[test]
    fn fading_the_veil_or_a_light_keeps_translucent_artwork_translucent() {
        let r = Renderer::new(Backend::Software).unwrap();
        let crop = Rect {
            right: 100,
            bottom: 60,
            ..Rect::default()
        };
        let hole = Rect {
            left: 10,
            top: 10,
            right: 48,
            bottom: 48,
        };
        let mut src = Bitmap::new(crop.size());
        src.bgra.as_chunks_mut::<4>().0.fill([40, 65, 125, 128]);
        let img = r.image(&src).unwrap();
        let doc = Document::new(src.size);
        let mut target = r.offscreen(src.size).unwrap();
        let mut layer = SpotlightLayer::default();
        for (veil, strength) in [(0.5, 1.), (1., 0.5), (1., 1.)] {
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            layer.prepare_preview(
                &mut p,
                &img,
                &doc,
                crop,
                (crop.into(), crop),
                60,
                0,
                None,
                None,
            );
            layer.paint(
                &mut p,
                &img,
                crop,
                crop.into(),
                &[(hole.into(), strength)],
                veil,
            );
            p.finish().unwrap();
            let pixels = target.read_back().unwrap();
            for (x, amount) in [(24, 1. - strength), (80, veil)] {
                let [_, _, red, alpha] = pixels.pixel(x, 24).unwrap();
                assert_eq!(alpha, 128, "veil={veil} strength={strength} x={x}");
                assert!(red.abs_diff((125. * (1. - 0.6 * amount)).round() as u8) <= 1);
            }
        }
    }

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

    fn on_both_backends(check: impl Fn(&Renderer)) {
        for requested in [Backend::Software, Backend::Hardware] {
            let r = Renderer::new(requested).unwrap();
            eprintln!("Spotlight requested {requested:?}, using {:?}", r.backend());
            // Hardware falls back to WARP on a PC without a graphics card.
            if requested == Backend::Hardware && r.backend() == Backend::Software {
                continue;
            }
            assert_eq!(r.backend(), requested);
            check(&r);
        }
    }

    #[test]
    fn reduced_preview_keeps_the_corner_opaque_when_blur_changes() {
        on_both_backends(|r| {
            // Just over the reduction limit, with a narrow final column.
            let crop = Rect {
                right: 3200,
                bottom: 2700,
                ..Rect::default()
            };
            let shown = Rect {
                right: crop.right / 4,
                bottom: crop.bottom / 4,
                ..crop
            };
            let mut src = Bitmap::new(crop.size());
            src.bgra.fill(255);
            let image = r.image(&src).unwrap();
            let mut doc = Document::new(src.size);
            let mut target = r.offscreen(shown.size()).unwrap();
            let mut check = |doc: &Document| {
                let mut layer = SpotlightLayer::default();
                for blur in [1, 100, 0, 100, 99, 100] {
                    let mut p = target.begin().unwrap();
                    p.clear([0; 4]);
                    let view = (shown.into(), shown);
                    layer.prepare_preview(&mut p, &image, doc, crop, view, 60, blur, None, None);
                    assert_eq!(layer.reduction, 2);
                    layer.paint(&mut p, &image, crop, shown.into(), &[], 1.);
                    p.finish().unwrap();
                    let pixels = target.read_back().unwrap();
                    // The last column can lose one tile or all three. The
                    // dim-only filter softens the very edge of the picture.
                    let inset = if blur == 0 { 4 } else { 1 };
                    let x = shown.width() - inset;
                    for y in [128, 384, shown.height() - inset] {
                        assert_eq!(
                            pixels.pixel(x, y),
                            Some([102, 102, 102, 255]),
                            "{:?} blur {blur} at {x},{y}",
                            r.backend()
                        );
                    }
                }
            };
            check(&doc);
            doc.add(Object::Redaction(snip_draw::Redaction {
                rect: Rect {
                    left: 105,
                    top: 55,
                    right: 225,
                    bottom: 209,
                }
                .into(),
            }));
            check(&doc);
        });
    }

    #[test]
    fn strong_blur_keeps_a_one_pixel_strip_in_preview_and_output() {
        on_both_backends(|r| {
            for (right, bottom) in [(1, 64), (64, 1)] {
                let crop = Rect {
                    right,
                    bottom,
                    ..Rect::default()
                };
                let mut src = Bitmap::new(crop.size());
                src.bgra.fill(255);
                let image = r.image(&src).unwrap();
                let doc = Document::new(src.size);
                let mut target = r.offscreen(src.size).unwrap();
                for preview in [false, true] {
                    let mut layer = SpotlightLayer::default();
                    for blur in [83, 84, 100, 83] {
                        let mut p = target.begin().unwrap();
                        p.clear([0; 4]);
                        if preview {
                            let view = (crop.into(), crop);
                            layer.prepare_preview(
                                &mut p, &image, &doc, crop, view, 60, blur, None, None,
                            );
                        } else {
                            layer.prepare(&mut p, &image, &doc, crop, crop, 60, blur, None);
                        }
                        layer.paint(&mut p, &image, crop, crop.into(), &[], 1.);
                        p.finish().unwrap();
                        let pixels = target.read_back().unwrap();
                        assert_eq!(
                            pixels.pixel(0, 0),
                            Some([102, 102, 102, 255]),
                            "preview {preview} blur {blur}"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn a_failed_frame_leaves_no_tile_behind() {
        let r = Renderer::new(Backend::Software).unwrap();
        let crop = Rect {
            right: 300,
            bottom: 200,
            ..Rect::default()
        };
        let mut src = Bitmap::new(crop.size());
        src.bgra.fill(255);
        let image = r.image(&src).unwrap();
        let doc = Document::new(src.size);
        let mut target = r.offscreen(src.size).unwrap();
        let mut layer = SpotlightLayer::default();
        let mut frame = |blur, fails| {
            let mut p = target.begin().unwrap();
            if fails {
                // As a tile of the picture that could not be uploaded does.
                p.fail(WinError::new("test: upload", E_UNEXPECTED.0));
            }
            let view = (crop.into(), crop);
            layer.prepare_preview(&mut p, &image, &doc, crop, view, 60, blur, None, None);
            assert_eq!(p.finish().is_err(), fails);
            layer.tiles[0].bitmap.clone()
        };
        let failed = frame(40, true);
        let whole = frame(41, false);
        assert!(whole != failed);
        assert!(frame(42, false) == whole);
    }

    #[test]
    fn a_new_blur_keeps_the_tiles_and_matches_a_fresh_layer() {
        on_both_backends(new_blurs_match);
    }

    fn new_blurs_match(r: &Renderer) {
        let size = Size { w: 1300, h: 300 };
        let crop = Rect {
            right: 1300,
            bottom: 300,
            ..Rect::default()
        };
        let mut src = Bitmap::new(size);
        for (i, p) in src.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [(i * 11) as u8, (i / 17) as u8, (i * 83) as u8, 255];
        }
        let image = r.image(&src).unwrap();
        let mut doc = Document::new(size);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: Rect {
                left: 200,
                top: 100,
                right: 400,
                bottom: 200,
            }
            .into(),
        }));
        let hole = Rect {
            left: 180,
            top: 80,
            right: 300,
            bottom: 150,
        };
        let paint = |layer: &mut SpotlightLayer, shown: Rect, dim, blur| {
            let mut target = r.offscreen(shown.size()).unwrap();
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            let view = (shown.into(), shown);
            layer.prepare_preview(&mut p, &image, &doc, crop, view, dim, blur, None, None);
            layer.paint(&mut p, &image, crop, shown.into(), &[(hole.into(), 1.)], 1.);
            p.finish().unwrap();
            target.read_back().unwrap()
        };
        let half = Rect {
            right: 650,
            bottom: 150,
            ..crop
        };
        for shown in [crop, half] {
            let mut kept = SpotlightLayer::default();
            paint(&mut kept, shown, 60, 5);
            let tiles: Vec<_> = kept.tiles.iter().map(|t| t.bitmap.clone()).collect();
            assert_eq!(tiles.len(), 2);
            for (dim, blur) in [(60, 6), (60, 100), (80, 40), (80, 1)] {
                let live = paint(&mut kept, shown, dim, blur);
                assert!(kept.tiles.iter().map(|t| &t.bitmap).eq(&tiles));
                let fresh = paint(&mut SpotlightLayer::default(), shown, dim, blur);
                assert!(live == fresh, "dim {dim} blur {blur} at {shown:?}");
            }
            // Without blur the source is masked differently, so nothing is kept.
            let plain = paint(&mut kept, shown, 80, 0);
            assert!(plain == paint(&mut SpotlightLayer::default(), shown, 80, 0));
        }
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
    fn scaled_spotlight_blur_shows_the_current_dim_on_the_first_paint() {
        let r = Renderer::new(Backend::Software).unwrap();
        let crop = Rect {
            right: 200,
            bottom: 100,
            ..Rect::default()
        };
        let canvas = Rect {
            right: 168,
            bottom: 84,
            ..Rect::default()
        };
        let mut src = Bitmap::new(crop.size());
        src.bgra.fill(255);
        let image = r.image(&src).unwrap();
        let mut target = r.offscreen(canvas.size()).unwrap();
        let mut layer = SpotlightLayer::default();
        let doc = Document::new(crop.size());
        for (dim, grey) in [(60, 102), (80, 51)] {
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            layer.prepare_preview(
                &mut p,
                &image,
                &doc,
                crop,
                (canvas.into(), canvas),
                dim,
                20,
                None,
                None,
            );
            layer.paint(&mut p, &image, crop, canvas.into(), &[], 1.);
            p.finish().unwrap();
            assert_eq!(
                target.read_back().unwrap().pixel(40, 40),
                Some([grey, grey, grey, 255])
            );
        }
    }

    #[test]
    fn preview_covers_fractional_band_and_tile_edges_once() {
        let r = Renderer::new(Backend::Software).unwrap();
        let crop = Rect {
            right: 1153,
            bottom: 1117,
            ..Rect::default()
        };
        let canvas = Rect {
            right: 240,
            bottom: 175,
            ..Rect::default()
        };
        let mut target = r.offscreen(canvas.size()).unwrap();
        let doc = Document::new(crop.size());
        let mut src = Bitmap::new(crop.size());
        // The lights straddle the join of four tiles. The row and column
        // through that join cross the layer bounds but miss both lights.
        let a = Rect {
            left: 943,
            top: 968,
            right: 981,
            bottom: 999,
        };
        let lights = [(a.into(), 1.), (a.translate(87, 58).into(), 0.5)];
        for (blur, alpha) in [(20, 255), (0, 128)] {
            src.bgra.as_chunks_mut::<4>().0.fill([125, 75, 50, alpha]);
            let image = r.image(&src).unwrap();
            let mut layer = SpotlightLayer::default();
            for zoom in [0.84, 0.33, 0.5, 1.25, 1.5, 2.37] {
                let left = 112.35 - 1024. * zoom;
                let top = 88.75 - 1024. * zoom;
                let shown = RectF {
                    left,
                    top,
                    right: left + crop.width() as f32 * zoom,
                    bottom: top + crop.height() as f32 * zoom,
                };
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                layer.prepare_preview(
                    &mut p,
                    &image,
                    &doc,
                    crop,
                    (shown, canvas),
                    60,
                    blur,
                    None,
                    None,
                );
                p.clip_round_rect(shown, 12., |p| {
                    layer.paint(p, &image, crop, shown, &lights, 1.);
                });
                p.finish().unwrap();
                let result = target.read_back().unwrap();
                let check = |x, y| {
                    assert_eq!(
                        result.pixel(x, y),
                        Some([50, 30, 20, alpha]),
                        "zoom={zoom} blur={blur} at {x},{y}"
                    );
                };
                for x in 0..canvas.width() {
                    if (x as f32 - 112.).abs() < 90. * zoom {
                        check(x, 88);
                    }
                }
                for y in 0..canvas.height() {
                    if (y as f32 - 88.).abs() < 68. * zoom {
                        check(112, y);
                    }
                }
            }
        }
    }

    #[test]
    fn rounded_union_scales_once_and_keeps_shared_edges_lit() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 100, h: 60 };
        let crop = Rect {
            left: 0,
            top: 0,
            right: 100,
            bottom: 60,
        };
        let mut src = Bitmap::new(size);
        src.bgra.fill(255);
        let image = renderer.image(&src).unwrap();
        let left = Rect {
            left: 10,
            top: 10,
            right: 50,
            bottom: 50,
        };
        let right = left.translate(40, 0);
        let mut doc = Document::new(size);
        for scale in [100, 150, 200] {
            doc.set_capture_scale(scale);
            for zoom in [1, 2] {
                let shown = Rect {
                    right: 100 * zoom,
                    bottom: 60 * zoom,
                    ..crop
                };
                let mut target = renderer.offscreen(shown.size()).unwrap();
                let mut render = |lights: &[Aperture], preview| {
                    let mut p = target.begin().unwrap();
                    p.clear([0; 4]);
                    let mut layer = SpotlightLayer::default();
                    if preview {
                        layer.prepare_preview(
                            &mut p,
                            &image,
                            &doc,
                            crop,
                            (shown.into(), shown),
                            60,
                            0,
                            None,
                            None,
                        );
                    } else {
                        layer.prepare(&mut p, &image, &doc, crop, crop, 60, 0, None);
                    }
                    layer.paint(&mut p, &image, crop, shown.into(), lights, 1.);
                    p.finish().unwrap();
                    target.read_back().unwrap()
                };
                let pair = [(left.into(), 1.), (right.into(), 1.)];
                let joined = render(&pair, true);
                let single = render(&pair[..1], true);
                let double = render(&[pair[0], pair[0]], true);
                assert_eq!(
                    single
                        .bgra
                        .iter()
                        .zip(&double.bgra)
                        .filter(|(x, y)| x != y)
                        .count(),
                    0
                );

                let top = (10 * zoom) as u32;
                let radius = scale * 4 / 100 * zoom as u32;
                assert_eq!(joined.pixel(top, top), Some([102, 102, 102, 255]));
                assert_eq!(joined.pixel(top + radius, top), Some([255; 4]));
                let arc = joined.pixel(top + radius / 2, top).unwrap()[0];
                assert!(arc < 255, "{scale} {zoom} {arc}");
                for x in top + radius..9 * top - radius {
                    assert_eq!(joined.pixel(x, top), Some([255; 4]), "{x}");
                }
                let triple = [pair[0], pair[1], (left.translate(20, 0).into(), 1.)];
                assert_eq!(joined, render(&triple, true));
                let output = render(&triple, false);
                assert_eq!(output, render(&pair, false));
                // Away from the light, a scaled DrawImage can sample
                // beyond the border differently from DrawBitmap.
                let plain = render(&[], true);
                let native = render(&[], false);
                for y in 0..shown.height() {
                    for x in 0..shown.width() {
                        if (top..9 * top).contains(&x) && (top..5 * top).contains(&y) {
                            assert_eq!(joined.pixel(x, y), output.pixel(x, y), "{x},{y}");
                        } else {
                            assert_eq!(joined.pixel(x, y), plain.pixel(x, y));
                            assert_eq!(output.pixel(x, y), native.pixel(x, y));
                        }
                    }
                }
                assert_eq!(joined, render(&[pair[0], pair[1], pair[0]], true));
                let faded = render(
                    &[(left.into(), 0.5), (left.translate(20, 0).into(), 0.5)],
                    true,
                );
                assert_eq!(faded.pixel(2 * top, 2 * top), faded.pixel(4 * top, 2 * top));
                let mid = faded.pixel(4 * top, 2 * top).unwrap();
                assert!((177..=180).contains(&mid[0]) && mid[3] == 255, "{mid:?}");
            }
        }
        let tiny = RectF {
            left: 10.,
            top: 10.,
            right: 11.,
            bottom: 20.,
        };
        assert_eq!(SpotlightLayer::radius(tiny, 8.), 0.5);
    }

    #[test]
    fn rounded_preview_never_resamples_past_crop_or_through_a_box() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 256, h: 128 };
        let crop = Rect {
            left: 64,
            top: 0,
            right: 256,
            bottom: 128,
        };
        let mask = Rect {
            left: 64,
            top: 23,
            right: 100,
            bottom: 97,
        };
        let light = Rect {
            left: 100,
            top: 23,
            right: 150,
            bottom: 97,
        };
        let mut doc = Document::new(size);
        doc.set_capture_scale(150);
        doc.set_crop(Some(crop));
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: mask.into(),
        }));
        let shown = Rect {
            left: 0,
            top: 0,
            right: 288,
            bottom: 192,
        };
        let render = |secret, blur| {
            let mut src = Bitmap::new(size);
            for (i, p) in src.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let q = Point {
                    x: i as i32 % 256,
                    y: i as i32 / 256,
                };
                *p = if mask.contains(q) || q.x < crop.left {
                    [0, 0, secret, 255]
                } else {
                    [255; 4]
                };
            }
            let image = renderer.image(&src).unwrap();
            let mut layer = SpotlightLayer::default();
            let mut target = renderer.offscreen(shown.size()).unwrap();
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            layer.prepare_preview(
                &mut p,
                &image,
                &doc,
                crop,
                (shown.into(), shown),
                60,
                blur,
                None,
                None,
            );
            let lights = [(light.into(), 1.), (light.translate(-36, -23).into(), 0.6)];
            p.clip_round_rect(shown.into(), 12., |p| {
                layer.paint(p, &image, crop, shown.into(), &lights, 1.)
            });
            p.finish().unwrap();
            target.read_back().unwrap()
        };
        for blur in [0, 100] {
            let result = render(255, blur);
            assert_eq!(result, render(0, blur));
            assert_eq!(result.pixel(90, 90), Some([255; 4]));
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
