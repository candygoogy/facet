//! The screenshot pointer. Capture and analysis share the original monitor texture.
//! Only the parts under the pointer need two versions. Keep an embedded pointer
//! as it is unless it changed during acquisition and we can redraw the snapshot.

use super::{
    Clean, CleanFit, CleanParts, D3D11_BOX, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_OUTDUPL_FRAME_INFO,
    DuplicationPointer, Frozen, FrozenMonitor, Gpu, ID3D11DeviceContext, ID3D11Texture2D,
    IDXGIOutputDuplication, Method, Rect, Use, box_of, duplication_place,
};
use snip_geometry::Point;
use snip_win::{CursorFormat, CursorImage, CursorState};
use std::rc::Rc;
use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

pub(super) struct Snapshot {
    at: Point,
    image: CursorImage,
    animated: bool,
}

impl Snapshot {
    pub(super) fn copy(live: CursorState) -> Option<Self> {
        let (image, animated) = live.copy_for_capture()?;
        Some(Self {
            at: Point {
                x: live.x,
                y: live.y,
            },
            image,
            animated,
        })
    }

    pub(super) fn overlaps(&self, monitor: Rect) -> bool {
        self.image.bounds().intersect(&monitor).is_some()
    }

    pub(super) fn bounds(&self) -> Rect {
        self.image.bounds()
    }

    /// Only animations need a frame from the driver. A newer shape can have
    /// exactly the same position as the one that was current at the freeze.
    pub(super) fn take_frame(
        &mut self,
        session: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        pointer: DuplicationPointer,
        monitor: Rect,
    ) {
        let n = info.PointerShapeBufferSize;
        if !self.animated || n == 0 || n > 4 * 1024 * 1024 || !monitor.contains(self.at) {
            return;
        }
        let Some(origin) = duplication_place(Some(pointer), monitor) else {
            return;
        };
        let mut bytes = vec![0; n as usize];
        let mut used = 0;
        let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        // SAFETY: the session still holds this frame. The byte buffer has n bytes
        // and both output pointers are live for the call.
        let result = unsafe {
            session.GetFramePointerShape(n, bytes.as_mut_ptr().cast(), &mut used, &mut shape)
        };
        if result.is_ok() && used <= n {
            self.take_shape(origin, &shape, &bytes[..used as usize]);
        }
    }

    fn take_shape(&mut self, origin: Point, shape: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, bytes: &[u8]) {
        let (format, height) = match shape.Type as i32 {
            k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0
                && shape.Height.is_multiple_of(2) =>
            {
                (CursorFormat::Monochrome, shape.Height / 2)
            }
            k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 => {
                (CursorFormat::Colour, shape.Height)
            }
            k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 => {
                (CursorFormat::Masked, shape.Height)
            }
            _ => return,
        };
        // This position is the top-left, not the hotspot. A frame delivered after
        // the pointer moved must not move the copy taken at the start of the freeze.
        let bounds = Rect {
            left: origin.x,
            top: origin.y,
            right: origin.x.saturating_add_unsigned(shape.Width),
            bottom: origin.y.saturating_add_unsigned(height),
        };
        if self.animated
            && bounds.contains(self.at)
            && (bounds == self.image.bounds()
                || (origin.x.checked_add(shape.HotSpot.x) == Some(self.at.x)
                    && origin.y.checked_add(shape.HotSpot.y) == Some(self.at.y)))
            && let Some(image) = CursorImage::from_frame(bounds, format, shape.Pitch, bytes)
        {
            self.image = image;
        }
    }

    pub(super) fn include(self, gpu: &Gpu<'_>, monitors: &mut [FrozenMonitor]) {
        // A separate hardware pointer is reported on the output with its hotspot.
        // On the other side of a seam the same pointer can be reported invisible.
        let separate = monitors.iter().any(|m| {
            m.bounds.contains(self.at)
                && m.duplication_pointer
                    .is_some_and(|p| p.updated && p.separate)
        });
        let mut moved = Vec::new();
        for m in monitors {
            let Some(part) = self.image.bounds().intersect(&m.bounds) else {
                continue;
            };
            if separate && !m.bounds.contains(self.at) && m.method == Method::Duplication {
                m.obscured = None;
                m.clean = Clean::NotNeeded;
            }
            let parts = if m.obscured.is_some() {
                // A worker may still be comparing this texture. Leave it untouched.
                Vec::new()
            } else {
                // GDI or a graphics failure must not cost the user the capture.
                let Some(views) = Views::draw(gpu, m.bounds, &m.texture, part, &self.image) else {
                    continue;
                };
                views.apply(gpu.context, m.bounds, &mut m.texture, true);
                vec![views]
            };
            let layer = m.cursor.insert(Box::new(Layer {
                at: self.at,
                shown: true,
                parts,
                redraw: None,
            }));
            if matches!(m.clean, Clean::Pending { moved: true, .. }) {
                moved.push(layer);
            }
        }
        // Only a moving embedded pointer needs its private shape after the freeze.
        // It can straddle monitors whose clean frames arrive independently.
        if !moved.is_empty() {
            let image = Rc::new(self.image);
            for layer in moved {
                layer.redraw = Some(Rc::clone(&image));
            }
        }
    }
}

impl Frozen {
    /// Hotspot of the screenshot pointer in physical desktop pixels, if included.
    pub fn pointer_at(&self) -> Option<Point> {
        self.monitors
            .iter()
            .find_map(|m| m.cursor.as_ref().map(|c| c.at))
    }

    /// Hide the frozen pointer for the colour picker, text extractor or video side,
    /// or show it again on returning to screenshots. True if the drawn image changed.
    pub fn show_pointer(&mut self, show: bool) -> bool {
        let mut changed = false;
        for m in &mut self.monitors {
            if let Some(layer) = &mut m.cursor
                && layer.shown != show
            {
                layer.shown = show;
                for views in &layer.parts {
                    views.apply(&self.context, m.bounds, &mut m.texture, show);
                    changed = true;
                }
            }
        }
        changed
    }
}

pub(super) struct Layer {
    at: Point,
    shown: bool,
    /// Empty only when Windows drew the pointer and there is no clean picture yet.
    parts: Vec<Views>,
    redraw: Option<Rc<CursorImage>>,
}

impl Layer {
    pub(super) fn shown(&self) -> bool {
        self.shown
    }

    pub(super) fn needs_redraw(&self) -> bool {
        self.redraw.is_some()
    }

    pub(super) fn whole_clean(&self, monitor: Rect) -> Option<&ID3D11Texture2D> {
        self.parts
            .first()
            .filter(|v| v.bounds == monitor)
            .map(|v| &v.clean)
    }

    /// The worker found matching pixels outside the pointer, or chose to take the
    /// whole image. Keep the two matching regions only, except for a whole replacement
    /// (HDR, for example), where both complete frames are already available.
    pub(super) fn keep_clean(
        &mut self,
        gpu: &Gpu<'_>,
        monitor: Rect,
        texture: &mut ID3D11Texture2D,
        clean: &ID3D11Texture2D,
        hdr: bool,
        parts: CleanParts,
    ) -> CleanFit {
        let fit = match parts {
            Ok(_) if hdr => CleanFit::Whole("HDR monitor"),
            Ok(parts) => CleanFit::Pointer(parts),
            Err(fit) => fit,
        };
        if matches!(fit, CleanFit::Kept(_)) {
            return fit;
        }
        // The embedded shape or position changed during acquisition. Draw only
        // on the worker's whole clean image, never on top of the old pointer.
        if let Some(image) = self.redraw.take()
            && let Some(part) = image.bounds().intersect(&monitor)
            && let Some(views) = Views::draw(gpu, monitor, clean, part, &image)
        {
            *texture = clean.clone();
            if self.shown {
                views.apply(gpu.context, monitor, texture, true);
            }
            self.parts.push(views);
            return fit;
        }
        if let CleanFit::Pointer(parts) = fit {
            for part in parts.into_iter().filter(|r| !r.is_empty()) {
                let Some(area) = box_of(part, monitor.width(), monitor.height()) else {
                    continue;
                };
                let (Some(shown), Some(clean)) =
                    (crop(gpu, texture, &area), crop(gpu, clean, &area))
                else {
                    self.parts.clear();
                    break;
                };
                let bounds = part
                    .translate(monitor.left, monitor.top)
                    .intersect(&monitor);
                if let Some(bounds) = bounds {
                    self.parts.push(Views {
                        bounds,
                        shown,
                        clean,
                    });
                }
            }
            if !self.parts.is_empty() {
                if !self.shown {
                    for views in &self.parts {
                        views.apply(gpu.context, monitor, texture, false);
                    }
                }
                return fit;
            }
        }
        self.parts.push(Views {
            bounds: monitor,
            shown: texture.clone(),
            clean: clean.clone(),
        });
        if !self.shown {
            *texture = clean.clone();
        }
        match fit {
            CleanFit::Pointer(_) => CleanFit::Whole("could not keep the pointer patch"),
            _ => fit,
        }
    }

    /// Overlay just the original pixels on a readback for analysis. No change to
    /// the picture being displayed, and no wait for the GPU.
    pub(super) fn clean_read(
        &self,
        context: &ID3D11DeviceContext,
        staged: &ID3D11Texture2D,
        read: Rect,
    ) {
        for views in &self.parts {
            copy_overlap(context, staged, read, &views.clean, views.bounds);
        }
    }
}

/// A pair of small textures at the same desktop coordinates.
struct Views {
    bounds: Rect,
    shown: ID3D11Texture2D,
    clean: ID3D11Texture2D,
}

impl Views {
    fn draw(
        gpu: &Gpu<'_>,
        monitor: Rect,
        source: &ID3D11Texture2D,
        part: Rect,
        image: &CursorImage,
    ) -> Option<Self> {
        // The kept texture is SDR even on an HDR monitor. Read only the cursor's
        // background after tone mapping, so AND/XOR and blending see the final colours.
        let area = area(part, monitor);
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        let staging = gpu.stage(source, &area, format).ok()??;
        let (w, h) = (part.width(), part.height());
        let row = w as usize * 4;
        let mut pixels = staging
            .map_rows(true, |data, pitch| {
                let mut packed = Vec::with_capacity(row * h as usize);
                for src in data.chunks(pitch).take(h as usize) {
                    packed.extend_from_slice(&src[..row]);
                }
                packed
            })
            .ok()??;
        if !image.draw(part, &mut pixels) {
            return None;
        }
        let shown = gpu.texture(w, h, format, Use::Shown, Some(&pixels)).ok()?;
        let clean = crop(gpu, source, &area)?;
        Some(Self {
            bounds: part,
            shown,
            clean,
        })
    }

    fn apply(
        &self,
        context: &ID3D11DeviceContext,
        monitor: Rect,
        current: &mut ID3D11Texture2D,
        show: bool,
    ) {
        let source = if show { &self.shown } else { &self.clean };
        if self.bounds == monitor {
            *current = source.clone();
        } else {
            copy_overlap(context, current, monitor, source, self.bounds);
        }
    }
}

fn crop(gpu: &Gpu<'_>, source: &ID3D11Texture2D, area: &D3D11_BOX) -> Option<ID3D11Texture2D> {
    let patch = gpu
        .texture(
            area.right - area.left,
            area.bottom - area.top,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            Use::Shown,
            None,
        )
        .ok()?;
    // SAFETY: source and new patch are BGRA8 on this device. The box is inside
    // the source and the destination has exactly its dimensions.
    unsafe {
        gpu.context
            .CopySubresourceRegion(&patch, 0, 0, 0, 0, source, 0, Some(area))
    };
    Some(patch)
}

/// A box in a texture whose desktop bounds contain the entire part.
pub(super) fn area(part: Rect, bounds: Rect) -> D3D11_BOX {
    debug_assert_eq!(part.intersect(&bounds), Some(part));
    D3D11_BOX {
        left: part.left.abs_diff(bounds.left),
        top: part.top.abs_diff(bounds.top),
        front: 0,
        right: part.right.abs_diff(bounds.left),
        bottom: part.bottom.abs_diff(bounds.top),
        back: 1,
    }
}

fn copy_overlap(
    context: &ID3D11DeviceContext,
    dest: &ID3D11Texture2D,
    dest_bounds: Rect,
    source: &ID3D11Texture2D,
    source_bounds: Rect,
) {
    if let Some(part) = dest_bounds.intersect(&source_bounds) {
        let area = area(part, source_bounds);
        let x = part.left.abs_diff(dest_bounds.left);
        let y = part.top.abs_diff(dest_bounds.top);
        // SAFETY: both are BGRA8 textures on the same device. The intersection
        // clips the source box and destination offsets to the two textures.
        unsafe { context.CopySubresourceRegion(dest, 0, x, y, 0, source, 0, Some(&area)) };
    }
}

#[cfg(test)]
mod tests;
