//! A picture larger than the graphics card's largest bitmap, held as tiles behind one
//! [`super::Image`].
//!
//! Along a side longer than [`MAX_SIDE`] the picture is cut into spans: each tile owns its
//! *core* and holds [`OVERLAP`] picture pixels more on each side that meets another tile.
//! A tile is drawn clipped (aliased) to its core, so every target pixel comes from exactly
//! one tile, and the filters reading round a pixel near the cut read the same picture
//! pixels as from one bitmap: no seam, no row blended or lost. A side within the limit is
//! one span, so a picture within it never comes here.

use std::cell::RefCell;
use std::sync::{Arc, Weak};
use std::thread::{Builder, JoinHandle};

use snip_geometry::{Bitmap, Size};
use snip_win::WinError;
use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_NONE, ID2D1Bitmap1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::core::Interface;

use super::{DeviceState, props, win};

/// Direct2D's largest bitmap side on feature level 10 and up.
pub(crate) const MAX_SIDE: u32 = 16_384;

/// Picture pixels a tile holds past its core on each side that meets another tile: more
/// than the high-quality cubic filter reads round a pixel down to 10 % (the editor's least
/// zoom: its pre-scaling by up to 10 and its cubic kernel reaching two of those pixels),
/// and more than a target pixel's antialiased edge then.
pub(crate) const OVERLAP: u32 = 64;

/// Where tiles start along a side that is cut, in picture pixels: a multiple of every
/// power of two up to 1024. Direct2D's high-quality cubic filter first scales a picture
/// down by a power of two, in blocks counted from the bitmap's own first pixel (measured at
/// 50 % and 25 %: the same rows give the same pixels from any bitmap whose first row is on
/// that grid); tiles starting on it count their blocks where the whole picture does. At
/// other zooms its output depends on more of the bitmap's layout, even between two plain
/// bitmaps, and a tile draws its pixels as a bitmap of its own rows would.
pub(crate) const ALIGN: u32 = 1024;

/// How far apart tiles start along a side that is cut: four times [`ALIGN`]. A tile is
/// made the first time it is drawn ([`super::Renderer::image_of`]); one of 4096 rows of a
/// 3840-pixel-wide picture (64 MB) takes about 6 ms to make, so a painting that shows one
/// not made yet waits that long, unless [`super::Image::prepare_row`] started it
/// (measured: a tile of 15,360 rows took 24 ms, all of a 3840 x 30,000 picture 32 ms
/// before its first frame). The overlaps add 3 % to the picture's memory on the card.
pub(crate) const STEP: u32 = 4 * ALIGN;

/// One tile's extent along one side, in picture pixels, each `(start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    /// The part this tile draws.
    pub(crate) core: (u32, u32),
    /// The part it holds: its core and the overlaps.
    pub(crate) held: (u32, u32),
}

/// Refuses a bitmap with a side over [`MAX_SIDE`], as a graphics card does: the software
/// renderer takes larger ones, so a test on it would not see one asked for.
pub(crate) fn within_one_bitmap(w: u32, h: u32) -> windows::core::Result<()> {
    if w > MAX_SIDE || h > MAX_SIDE {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    }
    Ok(())
}

/// Whether a picture of `size` must be held in tiles.
pub(crate) fn needs_tiles(size: Size) -> bool {
    size.w > MAX_SIDE || size.h > MAX_SIDE
}

/// The spans of a side `len` long: one for the whole side when it fits in [`MAX_SIDE`],
/// else tile `k` holding from `k * step` and owning from `overlap` further on (the first
/// from 0), each holding `overlap` past the end of its core.
pub(crate) fn spans(len: u32, step: u32, overlap: u32) -> Vec<Span> {
    if len <= MAX_SIDE || step == 0 {
        return vec![Span {
            core: (0, len),
            held: (0, len),
        }];
    }
    let starts = |k: u32| if k == 0 { 0 } else { k * step + overlap };
    let mut out = Vec::with_capacity(len.div_ceil(step) as usize);
    let mut k = 0;
    while starts(k) < len {
        let core = (starts(k), starts(k + 1).min(len));
        out.push(Span {
            core,
            held: (k * step, core.1.saturating_add(overlap).min(len)),
        });
        k += 1;
    }
    out
}

/// A tile being made on a thread of its own, for the first painting that needs it. The
/// thread has the Direct3D device and the picture only; Direct2D stays on the painting one.
struct Upload {
    row: usize,
    task: JoinHandle<Option<ID3D11Texture2D>>,
}

/// The tiles of one picture: made at once ([`super::Renderer::image`]) or each the first
/// time a painting needs it, from the picture kept ([`super::Renderer::image_of`]).
pub(crate) struct Tiles {
    /// Along x.
    pub(crate) cols: Vec<Span>,
    /// Along y.
    pub(crate) rows: Vec<Span>,
    /// Row by row, `cols.len()` a row; `None` until made.
    bitmaps: RefCell<Vec<Option<ID2D1Bitmap1>>>,
    /// The picture the tiles not made yet come from; let go once all are made.
    source: RefCell<Option<Arc<Bitmap>>>,
    /// A fully viewed picture can still be open in the editor.
    original: Weak<Bitmap>,
    pending: RefCell<Option<Upload>>,
}

impl Tiles {
    /// The tiles of a picture of `size`, none made yet.
    pub(crate) fn new(size: Size, source: Option<Arc<Bitmap>>) -> Tiles {
        let cols = spans(size.w, STEP, OVERLAP);
        let rows = spans(size.h, STEP, OVERLAP);
        let n = cols.len() * rows.len();
        Tiles {
            cols,
            rows,
            bitmaps: RefCell::new(vec![None; n]),
            original: source.as_ref().map(Arc::downgrade).unwrap_or_default(),
            source: RefCell::new(source),
            pending: RefCell::new(None),
        }
    }

    /// How many tiles are on the graphics card, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn made(&self) -> usize {
        self.bitmaps.borrow().iter().filter(|b| b.is_some()).count()
    }

    /// Flattening can copy unmarked bands from the original as long as it is
    /// still around, even after the last tile releases its strong reference.
    pub(crate) fn source(&self) -> Option<Arc<Bitmap>> {
        self.original.upgrade()
    }

    /// Makes every tile from `b` (the picture, `size` checked by the caller).
    pub(crate) fn make_all(&self, dev: &DeviceState, b: &Bitmap) -> Result<(), WinError> {
        for j in 0..self.rows.len() {
            for i in 0..self.cols.len() {
                let made = upload(dev, b, self.cols[i], self.rows[j])?;
                self.bitmaps.borrow_mut()[j * self.cols.len() + i] = Some(made);
            }
        }
        self.source.borrow_mut().take();
        Ok(())
    }

    /// Tile `i` across, `j` down: made now from the picture kept if it is not yet.
    pub(crate) fn bitmap(
        &self,
        dev: &DeviceState,
        i: usize,
        j: usize,
    ) -> Result<ID2D1Bitmap1, WinError> {
        let at = j * self.cols.len() + i;
        if let Some(Some(b)) = self.bitmaps.borrow().get(at) {
            return Ok(b.clone());
        }
        let made = {
            let source = self.source.borrow();
            let Some(b) = source.as_deref() else {
                return Err(WinError::new(
                    "render: a tile with no picture to make it from",
                    windows::Win32::Foundation::E_UNEXPECTED.0,
                ));
            };
            // Made ahead: waited for if need be, as this painting shows it.
            let ready = self
                .pending
                .borrow_mut()
                .take_if(|job| job.row == at)
                .and_then(|job| job.task.join().ok().flatten())
                .and_then(|texture| wrap(dev, &texture).ok());
            match ready {
                Some(bitmap) => bitmap,
                None => upload(dev, b, self.cols[i], self.rows[j])?,
            }
        };
        let all = {
            let mut bitmaps = self.bitmaps.borrow_mut();
            if let Some(slot) = bitmaps.get_mut(at) {
                *slot = Some(made.clone());
            }
            bitmaps.iter().all(Option::is_some)
        };
        if all {
            self.source.borrow_mut().take();
        }
        Ok(made)
    }
}

impl super::Image {
    /// For a mark in a part of the picture that has never been shown,
    /// upload just the rows that will go to the encoder. Keep the saved
    /// tiles as they are and let the caller draw them if the upload fails.
    pub(crate) fn for_strip(
        &self,
        part: snip_geometry::Rect,
        strip: snip_geometry::Rect,
    ) -> Option<Self> {
        let tiles = self.tiles.as_deref()?;
        if tiles.cols.len() != 1
            || strip.is_empty()
            || strip.left < 0
            || strip.top < 0
            || strip.right as u32 > self.size.w
            || strip.bottom as u32 > self.size.h
            || needs_tiles(strip.size())
        {
            return None;
        }
        let bitmaps = tiles.bitmaps.borrow();
        let missing = tiles.rows.iter().zip(bitmaps.iter()).any(|(s, b)| {
            b.is_none() && (s.core.0 as i32) < part.bottom && s.core.1 as i32 > part.top
        });
        if !missing {
            return None;
        }
        let source = tiles.source.borrow();
        let original = source.as_deref()?;
        let span = |a: i32, b: i32| {
            let range = (a as u32, b as u32);
            Span {
                core: range,
                held: range,
            }
        };
        let bitmap = upload(
            &self.dev,
            original,
            span(strip.left, strip.right),
            span(strip.top, strip.bottom),
        )
        .ok()?;
        Some(Self {
            dev: self.dev.clone(),
            bitmap,
            tiles: None,
            size: strip.size(),
        })
    }

    /// Starts making the tile that draws picture row `y` on a thread, for a shared picture
    /// one tile across; nothing when it is made already or on its way. The painting that
    /// needs it waits for it, and makes any other tile, or one the thread could not make,
    /// itself: what is painted is the same either way.
    ///
    /// Never two at a time: a tile made ahead waits for the painting that needs it, until
    /// another is asked for, which takes its place once its thread is done (nothing before).
    pub fn prepare_row(&self, y: u32) {
        let Some(tiles) = &self.tiles else { return };
        if tiles.cols.len() != 1 {
            return;
        }
        let j = tiles.rows.partition_point(|r| r.core.1 <= y);
        let Some(&row) = tiles.rows.get(j) else {
            return;
        };
        let waits = |job: &Upload| job.row == j || !job.task.is_finished();
        if tiles.bitmaps.borrow()[j].is_some() || tiles.pending.borrow().as_ref().is_some_and(waits)
        {
            return;
        }
        let Some(b) = tiles.source.borrow().clone() else {
            return;
        };
        let col = tiles.cols[0];
        // SAFETY: a getter on the live device. A caller of Renderer::with_device
        // could have opted out of the device's usual thread safety.
        if unsafe { self.dev.d3d.GetCreationFlags() } & D3D11_CREATE_DEVICE_SINGLETHREADED.0 != 0 {
            return;
        }
        let d3d = self.dev.d3d.clone();
        // The one no painting needed goes before this one is made.
        tiles.pending.borrow_mut().take();
        if let Ok(task) = Builder::new()
            .name("snip-tile".into())
            .spawn(move || texture(&d3d, &b, col, row).ok())
        {
            *tiles.pending.borrow_mut() = Some(Upload { row: j, task });
        }
    }

    /// The row of tiles made ahead for no painting yet, for tests.
    #[cfg(feature = "test-support")]
    pub fn row_ahead(&self) -> Option<usize> {
        self.tiles
            .as_ref()?
            .pending
            .borrow()
            .as_ref()
            .map(|job| job.row)
    }
}

/// The bytes of `b` that a tile holding `col`, `row` reads: its `h` rows a full row of `b`
/// apart, the last one ending at the tile's edge.
fn held_pixels(b: &Bitmap, col: Span, row: Span) -> Result<&[u8], WinError> {
    let stride = b.size.w as usize * 4;
    let first = row.held.0 as usize * stride + col.held.0 as usize * 4;
    let last = (row.held.1 as usize - 1) * stride + col.held.1 as usize * 4;
    b.bgra.get(first..last).ok_or(WinError::new(
        "render: a tile outside its picture",
        windows::Win32::Foundation::E_INVALIDARG.0,
    ))
}

/// The part of `b` that tile `col`, `row` holds, as a texture of `d3d`: the device makes
/// resources on any thread. The same pixels and format as [`upload`] gives.
fn texture(
    d3d: &ID3D11Device,
    b: &Bitmap,
    col: Span,
    row: Span,
) -> Result<ID3D11Texture2D, WinError> {
    let pixels = held_pixels(b, col, row)?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: col.held.1 - col.held.0,
        Height: row.held.1 - row.held.0,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: b.size.w * 4,
        SysMemSlicePitch: 0,
    };
    let mut made = None;
    // SAFETY: `desc` is complete; `data` points to `Height` rows `SysMemPitch` bytes apart,
    // each with at least `Width * 4` bytes (the last one exactly), checked by
    // `held_pixels`, which outlive the call; the device copies them.
    unsafe { d3d.CreateTexture2D(&desc, Some(&data), Some(&mut made)) }
        .map_err(win("render: CreateTexture2D (tile)"))?;
    made.ok_or(WinError::new("render: CreateTexture2D (tile)", 0))
}

/// A tile the worker made, as a bitmap of the painting thread's context.
fn wrap(dev: &DeviceState, texture: &ID3D11Texture2D) -> Result<ID2D1Bitmap1, WinError> {
    dev.check()?;
    let surface: IDXGISurface = texture.cast().map_err(win("render: IDXGISurface"))?;
    let props = props(D2D1_BITMAP_OPTIONS_NONE, D2D1_ALPHA_MODE_PREMULTIPLIED);
    // SAFETY: `surface` and `props` are live; Direct2D checks the surface's device.
    let bitmap = unsafe {
        dev.resources
            .CreateBitmapFromDxgiSurface(&surface, Some(&props))
    }
    .map_err(win("render: CreateBitmapFromDxgiSurface"))?;
    dev.count(true);
    Ok(bitmap)
}

/// The part of `b` that tile `col`, `row` holds, on the graphics card: read in place from
/// `b`'s rows, no copy on the processor.
fn upload(dev: &DeviceState, b: &Bitmap, col: Span, row: Span) -> Result<ID2D1Bitmap1, WinError> {
    dev.check()?;
    let stride = b.size.w as usize * 4;
    let w = col.held.1 - col.held.0;
    let h = row.held.1 - row.held.0;
    let pixels = held_pixels(b, col, row)?;
    let props = props(D2D1_BITMAP_OPTIONS_NONE, D2D1_ALPHA_MODE_PREMULTIPLIED);
    // SAFETY: `pixels` holds `h` rows `stride` bytes apart, each with at least `w * 4`
    // bytes (the last one exactly), checked by `held_pixels`. Direct2D copies them.
    let bitmap = unsafe {
        dev.resources.CreateBitmap(
            D2D_SIZE_U {
                width: w,
                height: h,
            },
            Some(pixels.as_ptr().cast()),
            stride as u32,
            &props,
        )
    }
    .map_err(win("render: CreateBitmap"))?;
    dev.count(true);
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_painting_that_needs_the_prepared_tile_takes_it() {
        let r = crate::Renderer::new(crate::Backend::Software).unwrap();
        let image = r
            .image_of(&Arc::new(Bitmap::new(Size { w: 64, h: 20_000 })))
            .unwrap();
        let tiles = image.tiles.as_ref().unwrap();
        image.prepare_row(0);
        tiles.bitmap(&image.dev, 0, 1).unwrap();
        assert_eq!(tiles.pending.borrow().as_ref().unwrap().row, 0);
        tiles.bitmap(&image.dev, 0, 0).unwrap();
        assert!(tiles.pending.borrow().is_none());
        image.prepare_row(0);
        assert!(tiles.pending.borrow().is_none());
        assert_eq!(tiles.made(), 2);
    }

    /// Asked for while an earlier one is still being made, or while its result waits, a tile
    /// ahead never adds a second: the same row keeps it, another takes its place after it.
    #[test]
    fn only_one_tile_is_ever_made_ahead() {
        use std::sync::mpsc;
        let r = crate::Renderer::new(crate::Backend::Software).unwrap();
        let image = r
            .image_of(&Arc::new(Bitmap::new(Size { w: 64, h: 20_000 })))
            .unwrap();
        let tiles = image.tiles.as_ref().unwrap();
        let ahead = || {
            let pending = tiles.pending.borrow();
            pending
                .as_ref()
                .map(|job| (job.row, job.task.thread().id()))
        };
        let done = || {
            while !tiles.pending.borrow().as_ref().unwrap().task.is_finished() {
                std::thread::yield_now();
            }
        };
        // An upload held up for as long as the test wants.
        let (release, held) = mpsc::channel::<()>();
        let task = std::thread::spawn(move || {
            let _ = held.recv();
            None
        });
        *tiles.pending.borrow_mut() = Some(Upload { row: 1, task });
        let first = ahead();
        image.prepare_row(STEP + OVERLAP);
        image.prepare_row(2 * STEP + OVERLAP);
        assert_eq!(ahead(), first, "still being made: nothing else starts");
        drop(release);
        done();
        image.prepare_row(STEP + OVERLAP);
        assert_eq!(ahead(), first, "the same row keeps it");
        image.prepare_row(2 * STEP + OVERLAP);
        assert_eq!(ahead().unwrap().0, 2, "another row takes its place");
        assert_eq!(tiles.made(), 0);
    }

    #[test]
    fn a_side_within_the_limit_is_one_span() {
        for len in [1, 4000, MAX_SIDE] {
            assert_eq!(
                spans(len, STEP, OVERLAP),
                vec![Span {
                    core: (0, len),
                    held: (0, len)
                }]
            );
        }
    }

    #[test]
    fn cores_cover_the_side_once_and_tiles_start_on_the_filter_grid_within_the_limit() {
        assert_eq!(STEP, 4096);
        for len in [
            MAX_SIDE + 1,
            20_000,
            30_000,
            4 * STEP + OVERLAP + 1,
            100_000,
        ] {
            let s = spans(len, STEP, OVERLAP);
            assert!(s.len() >= 2, "{len}");
            assert_eq!(s[0].core.0, 0);
            assert_eq!(s.last().unwrap().core.1, len);
            for w in s.windows(2) {
                assert_eq!(w[0].core.1, w[1].core.0, "{len}: cores meet");
                assert_eq!(w[0].held.1, (w[0].core.1 + OVERLAP).min(len));
                assert_eq!(w[1].held.0, w[1].core.0 - OVERLAP);
            }
            for t in &s {
                assert_eq!(t.held.0 % ALIGN, 0, "{len}: {t:?}");
                assert!(t.held.1 - t.held.0 <= MAX_SIDE, "{len}: {t:?}");
                assert!(t.held.0 <= t.core.0 && t.core.1 <= t.held.1);
            }
        }
    }
}
