//! A screenshot and its analysis share one monitor texture. Only the small
//! rectangle under the frozen pointer has a version with and without the ink.

use super::{
    Clean, D3D11_BOX, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_OUTDUPL_FRAME_INFO, DuplicationPointer,
    Frozen, FrozenMonitor, Gpu, ID3D11DeviceContext, ID3D11Texture2D, IDXGIOutputDuplication,
    Method, Rect, Use, duplication_place,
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
    handle: isize,
    /// A different position or handle was seen, even if the pointer has since returned.
    saw_change: bool,
    image: CursorImage,
    animated: bool,
}

// A hardware pointer is reported on the output with its hotspot. On the other
// side of a seam the same pointer can be reported invisible.
fn separate_at(monitors: &[FrozenMonitor], at: Point) -> bool {
    monitors.iter().any(|m| {
        m.bounds.contains(at)
            && m.duplication_pointer
                .is_some_and(|p| p.updated && p.separate)
    })
}

/// With the screenshot pointer off there's no snapshot to tell us which other
/// outputs the shape covers. Wait for the hotspot output's report before
/// requesting any extra pictures, regardless of the order of the monitors.
pub(super) fn hidden_neighbours(
    monitors: &mut [FrozenMonitor],
    at: Point,
    bounds: impl Fn() -> Option<Rect>,
) -> impl Iterator<Item = &mut FrozenMonitor> {
    let separate = separate_at(monitors, at);
    monitors.iter_mut().filter(move |m| {
        !separate
            && !m.bounds.contains(at)
            && m.method == Method::Duplication
            && m.duplication_pointer
                .is_some_and(|p| !(p.updated && p.separate))
            && bounds().is_some_and(|r| r.intersect(&m.bounds).is_some())
    })
}

impl Snapshot {
    pub(super) fn copy(live: CursorState) -> Option<Self> {
        let (image, animated) = live.copy_for_capture()?;
        Some(Self {
            at: Point {
                x: live.x,
                y: live.y,
            },
            handle: live.handle,
            saw_change: false,
            image,
            animated,
        })
    }

    /// The pointer can cross to a later output while the frames are acquired.
    /// Only the original shape is drawn, but either output may need cleaning.
    pub(super) fn on_monitor(&mut self, monitor: Rect, now: Option<CursorState>) -> bool {
        let overlaps = |bounds: Rect| bounds.intersect(&monitor).is_some();
        let original = self.image.bounds();
        let Some(p) = now.filter(CursorState::drawn) else {
            return overlaps(original);
        };
        let dx = p.x.saturating_sub(self.at.x);
        let dy = p.y.saturating_sub(self.at.y);
        self.saw_change |= !self.matches(p);
        overlaps(original)
            || if p.handle == self.handle {
                overlaps(original.translate(dx, dy))
            } else {
                p.copy_image().is_none_or(|image| overlaps(image.bounds()))
            }
    }

    fn matches(&self, p: CursorState) -> bool {
        (p.x, p.y, p.handle) == (self.at.x, self.at.y, self.handle)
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
        if !self.animated
            || self.saw_change
            || n == 0
            || n > 4 * 1024 * 1024
            || !monitor.contains(self.at)
        {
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
            self.take_shape(
                origin,
                &shape,
                &bytes[..used as usize],
                snip_win::cursor_state(),
            );
        }
    }

    fn take_shape(
        &mut self,
        origin: Point,
        shape: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
        bytes: &[u8],
        current: Option<CursorState>,
    ) {
        // A program can replace an animated cursor without moving it. Its
        // new shape can have exactly the old size, position and hotspot.
        let Some(current) = current.filter(CursorState::drawn) else {
            return;
        };
        self.saw_change |= !self.matches(current);
        if !self.animated || self.saw_change {
            return;
        }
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
        if bounds.contains(self.at)
            && (bounds == self.image.bounds()
                || (origin.x.checked_add(shape.HotSpot.x) == Some(self.at.x)
                    && origin.y.checked_add(shape.HotSpot.y) == Some(self.at.y)))
            && let Some(image) = CursorImage::from_frame(bounds, format, shape.Pitch, bytes)
        {
            self.image = image;
        }
    }

    pub(super) fn include(self, gpu: &Gpu<'_>, monitors: &mut [FrozenMonitor]) {
        let separate = separate_at(monitors, self.at);
        let image = Rc::new(self.image);
        for m in monitors {
            if image.bounds().intersect(&m.bounds).is_none() {
                continue;
            }
            if separate
                && !self.saw_change
                && !m.bounds.contains(self.at)
                && m.method == Method::Duplication
            {
                m.pointer_in_picture = false;
                m.clean = Clean::NotNeeded;
            }
            let mut layer = Box::new(Layer {
                at: self.at,
                shown: true,
                views: None,
                failed: false,
            });
            if let Clean::Pending { snapshot, .. } = &mut m.clean {
                // Leave the worker's input untouched until it supplies the background.
                *snapshot = Some(Rc::clone(&image));
            } else if !m.pointer_in_picture
                && let Some(views) = layer.prepare(gpu, m.bounds, &m.texture, &image)
            {
                layer.install(gpu.context, m.bounds, &m.texture, views);
            }
            m.cursor = Some(layer);
        }
    }
}

impl Frozen {
    /// Hotspot of the screenshot pointer in physical desktop pixels, if included.
    pub fn pointer_at(&self) -> Option<Point> {
        self.monitors.iter().find_map(|m| {
            let layer = m.cursor.as_ref()?;
            (m.pointer_in_picture || !layer.failed).then_some(layer.at)
        })
    }

    /// An included pointer could not be drawn. That monitor kept its first
    /// picture, which may already contain the pointer.
    pub fn pointer_draw_failed(&self) -> bool {
        self.monitors
            .iter()
            .any(|m| m.cursor.as_ref().is_some_and(|c| c.failed))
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
                if let Some(views) = &layer.views {
                    views.apply(&self.context, m.bounds, &m.texture, show);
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
    /// Absent while Windows may already have drawn the pointer, or on failure.
    views: Option<Views>,
    failed: bool,
}

impl Layer {
    /// Prepare both views before changing any pixels. Retry a failed read,
    /// draw or allocation once on the same background with the same snapshot.
    pub(super) fn prepare(
        &mut self,
        gpu: &Gpu<'_>,
        monitor: Rect,
        texture: &ID3D11Texture2D,
        image: &CursorImage,
    ) -> Option<Views> {
        let draw = || Views::draw(gpu, monitor, texture, image);
        let views = draw().or_else(draw);
        self.failed = views.is_none();
        views
    }

    /// Install on the settled background, respecting a tool change that
    /// hid the pointer while the worker was still fetching the picture.
    pub(super) fn install(
        &mut self,
        context: &ID3D11DeviceContext,
        monitor: Rect,
        texture: &ID3D11Texture2D,
        views: Views,
    ) {
        if self.shown {
            views.apply(context, monitor, texture, true);
        }
        self.views = Some(views);
    }

    /// Would a screenshot of this area differ from the analysis picture?
    pub(super) fn drawn_in(&self, part: Rect) -> bool {
        self.shown
            && self
                .views
                .as_ref()
                .is_some_and(|v| v.bounds.intersect(&part).is_some())
    }

    pub(super) fn clean_read(
        &self,
        context: &ID3D11DeviceContext,
        staged: &ID3D11Texture2D,
        read: Rect,
    ) {
        if self.shown
            && let Some(views) = &self.views
        {
            copy_overlap(context, staged, read, &views.clean, views.bounds);
        }
    }
}

/// A pair of small textures at the same desktop coordinates.
pub(super) struct Views {
    bounds: Rect,
    shown: ID3D11Texture2D,
    clean: ID3D11Texture2D,
}

impl Views {
    fn draw(
        gpu: &Gpu<'_>,
        monitor: Rect,
        source: &ID3D11Texture2D,
        image: &CursorImage,
    ) -> Option<Self> {
        #[cfg(test)]
        if tests::draw_fails() {
            return None;
        }
        let part = image.bounds().intersect(&monitor)?;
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
        current: &ID3D11Texture2D,
        show: bool,
    ) {
        let source = if show { &self.shown } else { &self.clean };
        copy_overlap(context, current, monitor, source, self.bounds);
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
