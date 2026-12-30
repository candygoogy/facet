//! Staging textures kept from one read back to the next.
//!
//! A new staging texture costs little to make, but the first copy into it and the first read
//! of it pay for its memory: about 1.4 ms more for a 4K picture on the RX 9070 XT (2.1 ms
//! against 0.7 ms with a kept one, `measure_staging_fresh_against_reused`). So a large one is
//! kept once its read back is done, and a later read of the same size or smaller on the same
//! device and in the same format takes it: the part is copied into its top-left corner, and
//! readers go by the row pitch the map gives. A completed edge read already contains the
//! whole monitor. While those pixels still belong to the same frozen picture, a selection
//! can map the relevant rows directly, without another copy.
//!
//! A texture goes back only once nothing uses it any more: neither its [`Staged`] nor a
//! [`Mapped`] view of it, which may still be read on the copy thread. At most [`KEPT`] stay,
//! the largest; [`trim_idle`] lets go of all of them with Core's idle trim, so Facet at rest
//! holds none, and the first capture after it makes its own as before.
//!
//! [`Staged`]: crate::freeze::Staged
//! [`Mapped`]: crate::freeze::Mapped

use std::cell::Cell;
use std::num::NonZeroU64;
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

/// A small part uses a kept texture only if the pixels are already there.
/// Otherwise its own texture is quick to make and should not hold a large one up.
const KEEP_MIN: usize = 1 << 20;

/// Whether a BGRA read borrows a spare even without a match.
pub(crate) fn large_bgra(part: snip_geometry::Rect) -> bool {
    u64::from(part.width()) * u64::from(part.height()) >= (KEEP_MIN / 4) as u64
}

/// How many textures of one device stay kept at most: one per monitor of a two-monitor read, and the edge
/// read's.
const KEPT: usize = 3;

/// Identity of one monitor in one freeze. Only assigned for a whole, immutable picture.
/// A texture address would also identify the next freeze if its destination is reused.
pub(crate) type Frame = OnceLock<NonZeroU64>;

/// How this read relates to a completed analysis of one frozen monitor.
pub(crate) enum Read<'a> {
    Independent,
    Background(&'a Frame),
    WithPointer(NonZeroU64, D3D11_BOX),
}

impl<'a> Read<'a> {
    pub(crate) fn exact(&self) -> Option<&'a Frame> {
        match self {
            Self::Background(id) => Some(id),
            _ => None,
        }
    }
}

pub(crate) enum Transfer {
    Ready,
    Pointer(D3D11_BOX),
    Copy,
}

/// What a kept texture fits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Shape {
    /// The device it was made on, by address (a kept texture holds its device alive, so no
    /// other device can take that address while it is kept).
    device: usize,
    /// Assigned at checkout. A map can outlive a trim and even a new read on this device.
    generation: u64,
    /// Full picture at (0, 0), cleared on any other write.
    frame: Option<NonZeroU64>,
    format: DXGI_FORMAT,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

impl Shape {
    pub(crate) fn new(device: &ID3D11Device, format: DXGI_FORMAT, w: u32, h: u32) -> Self {
        Shape {
            device: device.as_raw() as usize,
            generation: 0,
            frame: None,
            format,
            w,
            h,
        }
    }

    /// Whether a texture of this shape can take a part of `need`'s size.
    fn holds(&self, need: &Shape) -> bool {
        self.device == need.device
            && self.format == need.format
            && self.w >= need.w
            && self.h >= need.h
    }

    fn area(&self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }
}

struct Kept(Shape, ID3D11Texture2D);

// SAFETY: a staging texture that nothing maps or uses while it is kept; Direct3D 11 resources
// may be released and handed to another thread (only the immediate context is bound to one),
// and `KEPT_TEXTURES`'s lock is held while one is taken or put back.
unsafe impl Send for Kept {}

struct Cache {
    kept: Vec<Kept>,
    /// Device address and generation, including while all its textures are in use.
    devices: Vec<(usize, u64)>,
    next: u64,
    last_frame: u64,
}

static KEPT_TEXTURES: Mutex<Cache> = Mutex::new(Cache {
    kept: Vec::new(),
    devices: Vec::new(),
    next: 0,
    last_frame: 0,
});

/// Prefer a completed read of this frame, otherwise take the smallest texture that fits.
/// Only `whole` reads can establish a match for a later selection. A small miss
/// leaves the cache alone and uses a one-off texture. A visible pointer never
/// changes the choice of texture, only how much of it needs overwriting.
pub(crate) fn take(
    mut need: Shape,
    read: Read<'_>,
    whole: bool,
    bytes: usize,
    last: Option<&Frame>,
) -> Option<(Shape, Option<ID3D11Texture2D>, Transfer)> {
    let frame = read.exact();
    let large = bytes >= KEEP_MIN;
    if !large {
        // Most small reads have no earlier edge read. Avoid the cache lock then.
        frame?.get()?;
    }
    let mut cache = KEPT_TEXTURES.lock().unwrap_or_else(PoisonError::into_inner);
    let wanted = frame.and_then(|id| {
        if whole && id.get().is_none() {
            // Exhaustion disables new matches. Never reuse an identity, even after a trim.
            cache.last_frame = cache.last_frame.checked_add(1)?;
            let _ = id.set(NonZeroU64::new(cache.last_frame)?);
        }
        id.get().copied()
    });
    need.frame = if whole { wanted } else { None };
    // Break only a tie between two interchangeable textures. Both have to pass
    // `holds` below. Taking a different shape can force a later allocation.
    let reserved = match cache.kept.as_slice() {
        [a, b] if large && (a.0.w, a.0.h) == (b.0.w, b.0.h) => last.and_then(Frame::get).copied(),
        _ => None,
    };
    if let Some(at) = cache
        .kept
        .iter()
        .enumerate()
        .filter(|(_, k)| k.0.holds(&need) && (large || k.0.frame == wanted))
        .min_by_key(|(_, k)| {
            (
                wanted.is_none() || k.0.frame != wanted,
                k.0.area(),
                reserved.is_some() && k.0.frame == reserved,
            )
        })
        .map(|(i, _)| i)
    {
        let Kept(mut shape, texture) = cache.kept.swap_remove(at);
        let transfer = if wanted.is_some() && shape.frame == wanted {
            Transfer::Ready
        } else {
            // Forget the old identity before any write, even if the read is cancelled.
            let previous = std::mem::replace(&mut shape.frame, need.frame);
            match read {
                Read::WithPointer(id, area) if previous == Some(id) => Transfer::Pointer(area),
                _ => Transfer::Copy,
            }
        };
        return Some((shape, Some(texture), transfer));
    }
    if !large {
        return None;
    }
    if let Some(&(_, generation)) = cache.devices.iter().find(|(d, _)| *d == need.device) {
        need.generation = generation;
    } else {
        cache.next = cache.next.wrapping_add(1);
        need.generation = cache.next;
        cache.devices.push((need.device, need.generation));
    }
    Some((need, None, Transfer::Copy))
}

/// Lets go of the kept textures of `device`, which each hold it, as its owner goes.
pub(crate) fn release_of(device: &ID3D11Device) {
    let address = device.as_raw() as usize;
    let mut cache = KEPT_TEXTURES.lock().unwrap_or_else(PoisonError::into_inner);
    cache.devices.retain(|(device, _)| *device != address);
    let gone: Vec<Kept> = cache
        .kept
        .extract_if(.., |k| k.0.device == address)
        .collect();
    // Released after the lock.
    drop(cache);
    drop(gone);
}

/// Keeps `texture`, which nothing uses any more, for a later read; if [`KEPT`] of its device
/// are kept already, the smallest of those goes.
pub(crate) fn put_back(shape: Shape, texture: ID3D11Texture2D) {
    let mut cache = KEPT_TEXTURES.lock().unwrap_or_else(PoisonError::into_inner);
    if !cache.devices.contains(&(shape.device, shape.generation)) {
        // The last map outlived the device's cache. Release it after unlocking.
        return;
    }
    let kept = &mut cache.kept;
    kept.push(Kept(shape, texture));
    let same = |k: &&Kept| k.0.device == shape.device;
    if kept.iter().filter(same).count() > KEPT
        && let Some(at) = kept
            .iter()
            .enumerate()
            .filter(|(_, k)| same(k))
            .min_by_key(|(_, k)| k.0.area())
            .map(|(i, _)| i)
    {
        // Released after the lock.
        let gone = kept.swap_remove(at);
        drop(cache);
        drop(gone);
    }
}

fn take_all() -> Vec<Kept> {
    let mut cache = KEPT_TEXTURES.lock().unwrap_or_else(PoisonError::into_inner);
    cache.devices.clear();
    std::mem::take(&mut cache.kept)
}

/// Lets go of every kept texture, as [`trim_idle`], and has their devices free them now:
/// Direct3D frees a texture only at its device's next flush, and nothing may be drawn for a
/// long time. Call on the thread that owns the devices' contexts ([`Gpu::owns_context`]).
///
/// [`Gpu::owns_context`]: crate::freeze::Gpu::owns_context
pub(crate) fn release_now() {
    let gone = take_all();
    let mut contexts: Vec<(usize, ID3D11DeviceContext)> = Vec::new();
    for Kept(shape, texture) in gone {
        if contexts.iter().all(|c| c.0 != shape.device) {
            // SAFETY: plain getters on a live texture and its device.
            let context = unsafe { texture.GetDevice().and_then(|d| d.GetImmediateContext()) };
            contexts.extend(context.ok().map(|c| (shape.device, c)));
        }
    }
    for (_, context) in contexts {
        // SAFETY: the context's own thread; it only submits what is queued.
        unsafe { context.Flush() };
    }
}

/// Lets go of every kept texture, for Core's idle trim, whose renderer flushes the device
/// after it.
pub(crate) fn trim_idle() {
    drop(take_all());
}

/// How many kept textures belong to `device`, for tests.
#[cfg(any(test, feature = "test-support"))]
pub fn kept_on(device: &ID3D11Device) -> usize {
    let address = device.as_raw() as usize;
    KEPT_TEXTURES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .kept
        .iter()
        .filter(|k| k.0.device == address)
        .count()
}

/// A staging texture lent to a [`crate::freeze::Staged`] and its maps: put back for a later read once
/// the last of them lets go of it ([`Lease::keep`]), else released as before.
pub(crate) struct Lease {
    keep: Option<(Shape, ID3D11Texture2D)>,
    mapped: Cell<bool>,
}

impl Lease {
    /// Puts `texture` back when the lease drops.
    pub(crate) fn keep(shape: Shape, texture: ID3D11Texture2D, completed: bool) -> Self {
        Lease {
            keep: Some((shape, texture)),
            // Cancelling a speculative read that queued no copy leaves the
            // previous read's completed pixels intact.
            mapped: Cell::new(completed),
        }
    }

    /// A texture that is not kept: released with its last reference, as before.
    pub(crate) fn none() -> Self {
        Lease {
            keep: None,
            mapped: Cell::new(false),
        }
    }

    /// Only keep a frame match after a successful map. A cancelled read can
    /// drop its lease before a fresh copy has even been flushed.
    pub(crate) fn set_mapped(&self, mapped: bool) {
        self.mapped.set(mapped);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some((mut shape, texture)) = self.keep.take() {
            if !self.mapped.get() {
                shape.frame = None;
            }
            put_back(shape, texture);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::freeze::{Gpu, Use};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    /// The idle trim empties every device's kept textures: the tests that count them take
    /// turns.
    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    fn area(left: u32, top: u32, right: u32, bottom: u32) -> D3D11_BOX {
        D3D11_BOX {
            left,
            top,
            front: 0,
            right,
            bottom,
            back: 1,
        }
    }

    pub(crate) fn software_device() -> (ID3D11Device, ID3D11DeviceContext) {
        let (mut device, mut context) = (None, None);
        // SAFETY: plain device creation; the out pointers are live locals.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .unwrap();
        (device.unwrap(), context.unwrap())
    }

    fn square(device: &ID3D11Device, context: &ID3D11DeviceContext) -> crate::freeze::Staged {
        let gpu = Gpu {
            device,
            context,
            owns_context: true,
        };
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        let source = gpu.texture(512, 512, format, Use::Shown, None).unwrap();
        gpu.stage(&source, &area(0, 0, 512, 512), format)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_late_map_cannot_put_a_retired_devices_texture_back() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (device, context) = software_device();
        let (other, second) = software_device();
        let unrelated = square(&other, &second);
        let staged = square(&device, &context);
        let mapped = staged.map(true).unwrap().unwrap();
        drop(staged);
        release_of(&device);
        drop(mapped);
        drop(unrelated);
        assert_eq!(kept_on(&device), 0, "the owner has already gone");
        assert_eq!(kept_on(&other), 1, "the other device still takes returns");
        release_of(&other);
    }

    #[test]
    fn only_a_new_read_can_repopulate_a_trimmed_cache() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (device, context) = software_device();
        let read = || square(&device, &context);
        for release in [trim_idle, release_now] {
            let old = read();
            release();
            let fresh = read();
            drop(old);
            assert_eq!(kept_on(&device), 0);
            drop(fresh);
            assert_eq!(kept_on(&device), 1);
        }
        trim_idle();
    }

    /// A large part's staging texture goes back only once its map is gone too, and a smaller
    /// later read takes it, its part in the top-left corner with the source's pixels exactly;
    /// a small read leaves it alone, and the idle trim lets go of it. The copies are waited
    /// for in Map with no deadline, so a loaded machine slows the test down instead of failing.
    #[test]
    fn a_large_staging_texture_is_kept_after_its_last_map_and_serves_a_smaller_read() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (device, context) = software_device();
        let gpu = Gpu {
            device: &device,
            context: &context,
            owns_context: true,
        };
        let (w, h) = (1024u32, 512u32);
        let pixel = |x: u32, y: u32| [x as u8, y as u8, (x >> 8) as u8 * 16 + (y >> 8) as u8, 255];
        let bgra: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| pixel(x, y)))
            .collect();
        let source = gpu
            .texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Shown, Some(&bgra))
            .unwrap();

        let whole = gpu
            .stage(&source, &area(0, 0, w, h), DXGI_FORMAT_B8G8R8A8_UNORM)
            .unwrap()
            .unwrap();
        let mapped = whole.map(true).unwrap().unwrap();
        drop(whole);
        assert_eq!(kept_on(&device), 0, "kept while still mapped");
        assert_eq!(&mapped.data()[..16], &bgra[..16]);
        drop(mapped);
        assert_eq!(kept_on(&device), 1, "kept once nothing uses it");

        // 700 x 400 at (100, 50): over `KEEP_MIN`, so it takes the kept one.
        let (left, top, pw, ph) = (100u32, 50u32, 700u32, 400u32);
        assert!(pw as usize * ph as usize * 4 >= KEEP_MIN);
        let part = gpu
            .stage(
                &source,
                &area(left, top, left + pw, top + ph),
                DXGI_FORMAT_B8G8R8A8_UNORM,
            )
            .unwrap()
            .unwrap();
        assert_eq!(kept_on(&device), 0, "taken by the smaller read");
        let mismatches = part
            .map_rows(true, |data, pitch| {
                assert!(pitch >= w as usize * 4, "the kept texture's own pitch");
                (0..ph)
                    .flat_map(|y| (0..pw).map(move |x| (x, y)))
                    .filter(|&(x, y)| {
                        let at = y as usize * pitch + x as usize * 4;
                        data[at..at + 4] != pixel(left + x, top + y)
                    })
                    .count()
            })
            .unwrap()
            .unwrap();
        assert_eq!(mismatches, 0);
        drop(part);
        assert_eq!(kept_on(&device), 1);

        // A small read makes its own texture, as before, and keeps none.
        let small = gpu
            .stage(&source, &area(0, 0, 64, 64), DXGI_FORMAT_B8G8R8A8_UNORM)
            .unwrap()
            .unwrap();
        assert_eq!(kept_on(&device), 1);
        drop(small);
        assert_eq!(kept_on(&device), 1);

        trim_idle();
        assert_eq!(kept_on(&device), 0, "the idle trim lets go of them");
    }

    /// At most `KEPT` of a device stay, the largest.
    #[test]
    fn only_the_largest_kept_textures_stay() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (device, context) = software_device();
        let gpu = Gpu {
            device: &device,
            context: &context,
            owns_context: true,
        };
        let sizes = [(600u32, 500u32), (1024, 512), (512, 600), (800, 800)];
        let staged: Vec<_> = sizes
            .iter()
            .map(|&(w, h)| {
                let source = gpu
                    .texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Shown, None)
                    .unwrap();
                gpu.stage(&source, &area(0, 0, w, h), DXGI_FORMAT_B8G8R8A8_UNORM)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        drop(staged);
        let address = device.as_raw() as usize;
        let mut kept: Vec<(u32, u32)> = KEPT_TEXTURES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .kept
            .iter()
            .filter(|k| k.0.device == address)
            .map(|k| (k.0.w, k.0.h))
            .collect();
        kept.sort_unstable();
        assert_eq!(kept, [(512, 600), (800, 800), (1024, 512)]);
    }
}
