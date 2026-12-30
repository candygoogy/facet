//! One filtered copy of the source beneath all annotations. Neither the
//! light positions nor the pointer are part of the filter cache key.
use super::*;
use crate::renderer::Image;
use snip_draw::{Document, Object, frame::protected};
use windows::Win32::Graphics::Direct2D::Common::D2D1_BORDER_MODE_HARD;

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
    tiles: Vec<Tile>,
}

struct Tile {
    core: Rect,
    source: Rect,
    bitmap: ID2D1Bitmap1,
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
        self.prepare_input(p, image, doc, crop, area, dim, blur, draft, None, false);
    }

    /// Keep a masked, native-resolution source for interpolation in the editor.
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
        area: Rect,
        dim: u8,
        blur: u8,
        draft: Option<&Object>,
        hidden: Option<snip_draw::ObjectId>,
    ) {
        self.prepare_input(p, image, doc, crop, area, dim, blur, draft, hidden, true);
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
        preview: bool,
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
        let changed = self.preview != preview
            || self.input.as_ref() != Some(&image.bitmap)
            || self.crop != crop
            || self.dim != dim
            || self.blur != blur
            || !self.boxes.iter().copied().eq(boxes())
            || (blur != 0 && !self.protected.iter().copied().eq(masks()));
        if changed {
            self.tiles.clear();
            self.preview = preview;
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
        // A 4K picture fits one tile. A large output spans several
        // independent bands. Extend reads at internal seams, never past crop.
        for top in (crop.top..crop.bottom).step_by(4096) {
            for left in (crop.left..crop.right).step_by(4096) {
                let core = Rect {
                    left,
                    top,
                    right: (left + 4096).min(crop.right),
                    bottom: (top + 4096).min(crop.bottom),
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
        let margin = if self.blur > 0 || !self.boxes.is_empty() || self.dim == 0 {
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
        let copy = |p: &mut Painter<'_>, masks: &[Rect]| -> windows::core::Result<ID2D1Bitmap1> {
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
            Ok(raw)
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
            });
        }
        let surface = bitmap(p, source)?;
        let direct =
            self.blur == 0 && !image.is_tiled() && original.is_none() && self.boxes.is_empty();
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
        let matrix = effect(ctx, &CLSID_D2D1ColorMatrix)?;
        let k = 1. - f32::from(self.dim) / 100.;
        let values = [
            k, 0., 0., 0., 0., k, 0., 0., 0., 0., k, 0., 0., 0., 0., 1., 0., 0., 0., 0.,
        ];
        set(
            &matrix,
            D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0,
            D2D1_PROPERTY_TYPE_MATRIX_5X4,
            &floats20(&values),
        )?;
        let mut read = source.translate(-origin.x, -origin.y);
        if self.blur != 0 {
            let blur = effect(ctx, &CLSID_D2D1GaussianBlur)?;
            set_float(
                &blur,
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0,
                f32::from(self.blur) * 0.12,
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
        // SAFETY: the connected graph lives until drawing completes.
        let result = unsafe { matrix.GetOutput()? };
        if !p.paint_bitmap(&surface, Point::default(), |ctx| {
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
        Ok(Tile {
            core,
            source,
            bitmap: surface,
            original,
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
        let paint = |p: &mut Painter<'_>, cell: RectF, alpha: f32| {
            p.clip(map(cell), |p| {
                if alpha < 1. && self.tiles.first().is_none_or(|t|t.original.is_none()) {
                    p.bitmap(image, part, shown);
                }
                for tile in &self.tiles {
                    let Some(core) = tile.core.intersect(&part) else { continue };
                    p.clip(map(core.into()), |p| {
                        let dest = rect(map(tile.source.into()));
                        let mode = if sx == 1. && sy == 1. {
                            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                        } else {
                            windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
                        };
                        // SAFETY: prepared bitmaps of this device between BeginDraw and EndDraw.
                        unsafe {
                            if alpha < 1. && let Some(base)=&tile.original {
                                p.target.res.ctx.DrawBitmap(base,Some(&dest),1.,mode,None,None);
                            }
                            if alpha > 0. {
                                p.target.res.ctx.DrawBitmap(&tile.bitmap,Some(&dest),alpha,mode,None,None);
                            }
                        }
                    });
                }
            })
        };
        slices(part.into(), lights, veil, &mut |cell, alpha| {
            paint(p, cell, alpha)
        });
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
