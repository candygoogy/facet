//! Reading a selection back without waiting, on a software (WARP) device: no screen is
//! captured, no window shows. The frozen pictures are synthetic (`Frozen::from_pictures`).
//!
//! Built when `test-support` is on, as `cargo test --workspace` has it (snip-core's tests
//! turn it on).

// The helpers below are test code too, outside `#[test]` functions.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use snip_capture::{Frozen, Picture, Tap, read_region, start_luma_read, start_read};
use snip_geometry::{Bitmap, Layout, Monitor, MonitorId, Rect, Region};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;

fn device() -> ID3D11Device {
    let mut device = None;
    // SAFETY: the out pointer is valid; no adapter with WARP means the software rasteriser.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .unwrap();
    device.unwrap()
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// Two monitors side by side, the second shorter, so a selection across both has a gap.
fn two_monitors(left: Rect, right: Rect) -> Layout {
    let monitor = |id, bounds| Monitor {
        id: MonitorId(id),
        bounds,
        scale_percent: 100,
        hdr: false,
    };
    Layout::new(vec![monitor(1, left), monitor(2, right)]).unwrap()
}

fn layout() -> Layout {
    two_monitors(rect(0, 0, 64, 48), rect(64, 0, 112, 32))
}

fn large_layout() -> Layout {
    two_monitors(rect(0, 0, 1024, 768), rect(1024, 0, 1600, 512))
}

/// Each pixel holds its desktop x and y, and the monitor's number; alpha 0 as a desktop
/// frame may have it.
fn pictures(layout: &Layout) -> Vec<Bitmap> {
    layout
        .monitors()
        .iter()
        .map(|m| {
            let mut b = Bitmap::new(m.bounds.size());
            for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let x = m.bounds.left + (i as u32 % m.bounds.width()) as i32;
                let y = m.bounds.top + (i as u32 / m.bounds.width()) as i32;
                *px = [x as u8, y as u8, m.id.0 as u8 * 50, 0];
            }
            b
        })
        .collect()
}

/// Polls until the picture is back, as Core's loop does on later turns.
fn poll_until_ready(frozen: &Frozen, region: &Region) -> Picture {
    let mut readback = start_read(frozen, region).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(picture) = readback.poll().unwrap() {
            return picture;
        }
        assert!(Instant::now() < deadline, "the readback never became ready");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_reused_luma_grid_has_no_old_edges_between_monitors() {
    let layout = two_monitors(rect(-1024, -256, 0, 512), rect(0, 0, 576, 512));
    let bounds = layout.virtual_bounds();
    let frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let reference = start_luma_read(&frozen, bounds, Vec::new())
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(reference.sample(1024, 255), Some(0));
    for poll in [false, true] {
        let old = vec![211; reference.luma.len()];
        let storage = old.as_ptr();
        let mut read = start_luma_read(&frozen, bounds, old).unwrap();
        let grid = if poll {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(grid) = read.poll().unwrap() {
                    break grid;
                }
                assert!(Instant::now() < deadline, "luma read never finished");
                std::thread::yield_now();
            }
        } else {
            read.wait().unwrap()
        };
        assert_eq!(grid.sample(1024, 255), Some(0), "above the right monitor");
        assert_eq!(
            grid.luma.as_ptr(),
            storage,
            "reuse even after clearing gaps"
        );
        assert!(grid == reference, "poll={poll}");
    }
}

#[test]
fn a_polled_readback_gives_the_pixels_a_waited_one_does() {
    let layout = layout();
    let frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    // Across both monitors; rows 32..40 lie below the second one.
    let region = Region::Rect(rect(50, 20, 80, 40));
    let picture = poll_until_ready(&frozen, &region);
    let b = &picture.bitmap;
    assert_eq!((b.size.w, b.size.h), (30, 20));
    assert_eq!(b.pixel(0, 0), Some([50, 20, 50, 255]));
    assert_eq!(b.pixel(29, 11), Some([79, 31, 100, 255]));
    assert_eq!(
        b.pixel(29, 12),
        Some([0, 0, 0, 0]),
        "below the second monitor"
    );
    assert!(!picture.all_black);
    assert_eq!(read_region(&frozen, &region).unwrap(), picture.bitmap);
}

/// A selection over `OFF_THREAD_MIN` bytes is copied out of the mapped textures on the copy
/// thread, with the pixels a waited read gives: opaque on the monitors, transparent in the
/// gap below the second. One dropped while the copy thread copies it stops that copy.
#[test]
fn a_large_selection_is_copied_on_the_copy_thread() {
    let layout = large_layout();
    let frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let region = Region::Rect(layout.virtual_bounds());
    // Where the copy ran, as the tap's thread tells it: `copying()` can be missed when the
    // copy thread is done before the poll that handed it over returns.
    let read = |frozen: &Frozen| {
        let (on, thread) = std::sync::mpsc::channel();
        let mut readback = start_read(frozen, &region).unwrap();
        readback.tap(Box::new(Where(on)));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(picture) = readback.poll().unwrap() {
                let copying = thread.try_recv().ok().flatten().as_deref() == Some("snip-copy");
                return (picture, copying);
            }
            assert!(Instant::now() < deadline, "the readback never became ready");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let (picture, copying) = read(&frozen);
    assert!(copying, "copied on the copy thread");
    // Told when the copy thread is done: nothing has to look again and again.
    let (woke_tx, woke_rx) = std::sync::mpsc::channel();
    let woke_tx = std::sync::Mutex::new(woke_tx);
    let mut woken = start_read(&frozen, &region).unwrap();
    woken.wake_with(std::sync::Arc::new(move || {
        let _ = woke_tx.lock().map(|t| t.send(()));
    }));
    // The copy thread can be done before the poll that handed the picture over returns, and
    // that poll then brings it back: the wake still comes.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut back = None;
    while back.is_none() && !woken.copying() {
        back = woken.poll().unwrap();
        assert!(Instant::now() < deadline, "never handed to the copy thread");
    }
    assert!(
        woke_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "not woken"
    );
    let back = back.or_else(|| woken.poll().unwrap());
    assert_eq!(back.as_ref(), Some(&picture));
    let b = &picture.bitmap;
    assert_eq!((b.size.w, b.size.h), (1600, 768));
    assert_eq!(b.pixel(1000, 700), Some([232, 188, 50, 255]));
    assert_eq!(b.pixel(1500, 500), Some([220, 244, 100, 255]));
    assert_eq!(
        b.pixel(1500, 600),
        Some([0, 0, 0, 0]),
        "below the second monitor"
    );
    assert!(!picture.all_black);
    assert_eq!(read_region(&frozen, &region).unwrap(), picture.bitmap);

    // Cut short while the copy thread is on it: the gate holds the copy until it is let go
    // just before the drop, so the poll that hands it over can never bring it back done.
    let (go, gate) = std::sync::mpsc::channel();
    let mut cut_short = start_read(&frozen, &region).unwrap();
    cut_short.tap(Box::new(Gate(gate)));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cut_short.copying() {
        assert!(
            cut_short.poll().unwrap().is_none(),
            "came back before it was cut short"
        );
        assert!(Instant::now() < deadline, "never handed to the copy thread");
    }
    go.send(()).unwrap();
    drop(cut_short);
    assert_eq!(read(&frozen).0, picture);
}

/// Tells which thread asks for the rows (only a copy on the copy thread does); asks for none.
struct Where(std::sync::mpsc::Sender<Option<String>>);

impl Tap for Where {
    fn rows(&mut self, _: snip_geometry::Size) -> Option<&mut [u8]> {
        let _ = self
            .0
            .send(std::thread::current().name().map(str::to_owned));
        None
    }

    fn done(self: Box<Self>, _: bool) {}
}

/// Holds the copy thread at the start of a copy until the test lets it go; asks for no rows.
struct Gate(std::sync::mpsc::Receiver<()>);

impl Tap for Gate {
    fn rows(&mut self, _: snip_geometry::Size) -> Option<&mut [u8]> {
        let _ = self.0.recv();
        None
    }

    fn done(self: Box<Self>, _: bool) {}
}

/// Keeps the rows a read back writes and hands them over when told they are done.
struct Rows {
    rows: Vec<u8>,
    done: std::sync::mpsc::Sender<Option<Vec<u8>>>,
}

impl Tap for Rows {
    fn rows(&mut self, size: snip_geometry::Size) -> Option<&mut [u8]> {
        // Not zeroed: what no monitor covers must be written as zero by the read back.
        self.rows = vec![0xEE; size.w as usize * size.h as usize * 4];
        Some(&mut self.rows)
    }

    fn done(self: Box<Self>, written: bool) {
        let _ = self.done.send(written.then_some(self.rows));
    }
}

/// A tap gets the picture's own pixels bottom-up, transparent black in the gap below the
/// second monitor, before the picture is in, on the copy thread; a freeform's rows are cut
/// to its shape as its picture is. A small selection's tap (copied on this thread) writes
/// nothing.
#[test]
fn a_tap_gets_the_rows_bottom_up_before_the_picture() {
    let layout = large_layout();
    let frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let freeform = |points: &[(i32, i32)]| {
        let mut f = snip_geometry::FreeformPath::new();
        for &(x, y) in points {
            f.push(snip_geometry::Point { x, y });
        }
        Region::Path(f.close().unwrap())
    };
    for (region, written) in [
        (Region::Rect(rect(0, 0, 1600, 768)), true),
        (Region::Rect(rect(1000, 500, 1100, 520)), false),
        // Across both monitors and the gap below the second one.
        (
            freeform(&[(300, 10), (1500, 400), (1200, 760), (40, 600)]),
            true,
        ),
        (freeform(&[(0, 0), (20, 0), (0, 20)]), false),
    ] {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut readback = start_read(&frozen, &region).unwrap();
        readback.tap(Box::new(Rows {
            rows: Vec::new(),
            done: tx,
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        let picture = loop {
            if let Some(picture) = readback.poll().unwrap() {
                break picture;
            }
            assert!(Instant::now() < deadline, "the readback never became ready");
            std::thread::sleep(Duration::from_millis(1));
        };
        let rows = rx.try_recv().unwrap();
        assert_eq!(rows.is_some(), written, "{region:?}");
        let Some(rows) = rows else {
            continue;
        };
        let stride = picture.bitmap.size.w as usize * 4;
        let flipped: Vec<u8> = picture
            .bitmap
            .bgra
            .chunks_exact(stride)
            .rev()
            .flatten()
            .copied()
            .collect();
        assert!(rows == flipped, "the rows of {region:?} differ");
        if let Region::Path(path) = &region {
            // Cut to the shape: a corner of its bounds is outside it, its middle inside.
            assert_eq!(picture.bitmap.pixel(0, 0), Some([0, 0, 0, 0]));
            let b = path.bounds();
            let (x, y) = (b.width() / 2, b.height() / 2);
            assert_eq!(picture.bitmap.pixel(x, y).map(|p| p[3]), Some(255));
        }
    }
}

/// Both halves of this crop come from a full monitor read for magnetic edges.
/// Keep the crop pending while a new frame needs staging space on the same device.
#[test]
fn a_pending_crop_and_its_clipboard_rows_keep_the_previous_frame() {
    let device = device();
    let layout = two_monitors(rect(-901, -200, 0, 501), rect(0, -117, 823, 513));
    let bounds = layout.virtual_bounds();
    let crop = rect(-761, -139, 707, 513);
    let region = Region::Rect(crop);
    let frozen = Frozen::from_pictures(&device, &layout, &pictures(&layout)).unwrap();
    start_luma_read(&frozen, bounds, Vec::new())
        .unwrap()
        .wait()
        .unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let mut pending = start_read(&frozen, &region).unwrap();
    pending.tap(Box::new(Rows {
        rows: Vec::new(),
        done: tx,
    }));
    drop(frozen);

    let blank = layout
        .monitors()
        .iter()
        .map(|m| Bitmap::new(m.bounds.size()))
        .collect::<Vec<_>>();
    let next = Frozen::from_pictures(&device, &layout, &blank).unwrap();
    let black = read_region(&next, &Region::Rect(bounds)).unwrap();
    assert_eq!(black.pixel(0, 0), Some([0, 0, 0, 255]));

    let deadline = Instant::now() + Duration::from_secs(5);
    let image = loop {
        if let Some(picture) = pending.poll().unwrap() {
            break picture.bitmap;
        }
        assert!(Instant::now() < deadline, "the crop never became ready");
        std::thread::sleep(Duration::from_millis(1));
    };
    let rows = rx.try_recv().unwrap().unwrap();
    let stride = crop.width() as usize * 4;
    assert_eq!(image.size, crop.size());
    assert_eq!(rows.len(), image.bgra.len());
    for (i, row) in image.bgra.chunks_exact(stride).enumerate() {
        let y = crop.top + i as i32;
        let bottom_up = rows.len() - (i + 1) * stride;
        assert_eq!(row, &rows[bottom_up..bottom_up + stride], "row {y}");
        for (j, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
            let x = crop.left + j as i32;
            let expected = match (x, y) {
                (..0, 501..) | (0.., ..-117) => [0; 4],
                (..0, _) => [x as u8, y as u8, 50, 255],
                _ => [x as u8, y as u8, 100, 255],
            };
            assert_eq!(*pixel, expected, "desktop ({x}, {y})");
        }
    }
}

/// Magnetic edges' luma of a desktop over `OFF_THREAD_MIN` bytes is converted on the copy
/// thread, the same grid a waited read gives; one dropped before its pass is done stops it.
#[test]
fn a_large_luma_read_is_converted_on_the_copy_thread() {
    let layout = large_layout();
    let frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let bounds = layout.virtual_bounds();
    // The pass's thread is kept busy until the pass has been seen handed to it: a pass can
    // otherwise be done before the poll that handed it over returns.
    let (go, busy) = hold_background_thread();
    let mut readback = start_luma_read(&frozen, bounds, Vec::new()).unwrap();
    let (wake, ready) = std::sync::mpsc::channel();
    readback.wake_with(std::sync::Arc::new(move || {
        let _ = wake.send(Instant::now());
    }));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !readback.copying() {
        assert!(
            readback.poll().unwrap().is_none(),
            "converted on this thread"
        );
        assert!(Instant::now() < deadline, "never handed to the copy thread");
    }
    assert!(ready.try_recv().is_err());
    let release = Instant::now();
    go.send(()).unwrap();
    drop(busy);
    let at = ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let grid = readback.poll().unwrap().expect("wake preceded publication");
    println!(
        "release to wake {:?}, wake to grid {:?}",
        at - release,
        at.elapsed()
    );
    assert!(ready.try_recv().is_err());
    let waited = start_luma_read(&frozen, bounds, Vec::new())
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(grid, waited);
    assert_eq!(
        grid.sample(1000, 700),
        Some(snip_geometry::luma_bgra([232, 188, 50, 0]))
    );

    // Held again, so the pass is still waiting for its thread when it is dropped.
    let (go, busy) = hold_background_thread();
    let mut cut_short = start_luma_read(&frozen, bounds, grid.luma).unwrap();
    while !cut_short.copying() {
        assert!(cut_short.poll().unwrap().is_none(), "came back too soon");
        assert!(Instant::now() < deadline, "never handed to the copy thread");
    }
    assert!(
        cut_short.into_buffer().is_empty(),
        "the stopped pass keeps its buffer"
    );
    go.send(()).unwrap();
    drop(busy);
}

/// Keeps the thread that converts luma busy until the sender is used.
fn hold_background_thread() -> (std::sync::mpsc::Sender<()>, snip_win::CopyJob<()>) {
    let (go, hold) = std::sync::mpsc::channel::<()>();
    let busy = snip_win::background_off_thread(
        move |_: &std::sync::atomic::AtomicBool| {
            let _ = hold.recv();
        },
        None,
    );
    (go, busy)
}

#[test]
fn the_readback_outlives_the_frozen_screen() {
    let layout = layout();
    let frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let region = Region::Rect(rect(10, 10, 20, 20));
    let mut readback = start_read(&frozen, &region).unwrap();
    // Core drops the frozen screen as soon as the copy is queued.
    drop(frozen);
    let picture = readback.wait().unwrap();
    assert_eq!(picture.bitmap.pixel(0, 0), Some([10, 10, 50, 255]));
}

#[test]
fn a_black_selection_is_told() {
    let layout = layout();
    let black: Vec<Bitmap> = layout
        .monitors()
        .iter()
        .map(|m| Bitmap::new(m.bounds.size()))
        .collect();
    let frozen = Frozen::from_pictures(&device(), &layout, &black).unwrap();
    let picture = poll_until_ready(&frozen, &Region::Rect(rect(0, 0, 112, 48)));
    assert!(picture.all_black);
    assert_eq!(picture.bitmap.pixel(0, 0), Some([0, 0, 0, 255]));
}

/// The same pictures with every pixel's blue channel 200: tells the pointer-free picture
/// from the first one.
fn clean_pictures(layout: &Layout) -> Vec<Bitmap> {
    let mut out = pictures(layout);
    for b in &mut out {
        for px in b.bgra.as_chunks_mut::<4>().0 {
            px[0] = 200;
        }
    }
    out
}

/// Monitor `index`'s picture, with the clean pictures' pixels only inside `part` (its own
/// pixels).
fn clean_inside(layout: &Layout, index: usize, part: Rect) -> Bitmap {
    let mut b = pictures(layout).remove(index);
    let clean = clean_pictures(layout).remove(index);
    let w = layout.monitors()[index].bounds.width() as i32;
    let pixels = b.bgra.as_chunks_mut::<4>().0;
    for (i, (px, c)) in pixels
        .iter_mut()
        .zip(clean.bgra.as_chunks::<4>().0)
        .enumerate()
    {
        let (x, y) = (i as i32 % w, i as i32 / w);
        if part.contains(snip_geometry::Point { x, y }) {
            *px = *c;
        }
    }
    b
}

#[test]
fn a_capture_confirmed_before_the_pointer_free_picture_waits_for_it() {
    use snip_capture::CleanPicture;
    let layout = layout();
    let mut frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let clean = clean_pictures(&layout).remove(0);
    frozen
        .clean_later(0, Some(clean), Duration::from_millis(40))
        .unwrap();
    assert!(frozen.clean_pending());
    assert_eq!(frozen.notes()[0].clean(), CleanPicture::Pending);
    assert!(frozen.notes()[0].pointer_in_picture());
    // Not in yet: nothing changes without waiting.
    assert!(frozen.take_clean().is_empty());
    let settled = frozen.settle();
    assert_eq!(settled, vec![MonitorId(1)]);
    assert!(!frozen.clean_pending());
    let note = frozen.notes()[0];
    assert!(matches!(note.clean(), CleanPicture::Replaced(_)));
    assert!(!note.pointer_in_picture() && note.pointer_avoided());
    // The second monitor needed nothing.
    assert_eq!(frozen.notes()[1].clean(), CleanPicture::NotNeeded);
    let picture = read_region(&frozen, &Region::Rect(rect(10, 10, 11, 11))).unwrap();
    assert_eq!(picture.pixel(0, 0), Some([200, 10, 50, 255]));
}

#[test]
fn a_pointer_free_picture_that_came_in_is_taken_without_waiting_and_told() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let layout = layout();
    let mut frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let clean = clean_pictures(&layout).remove(1);
    frozen.clean_later(1, Some(clean), Duration::ZERO).unwrap();
    let told = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&told);
    frozen.notify_clean(move || flag.store(true, Ordering::SeqCst));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !told.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "never told");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(frozen.take_clean(), vec![MonitorId(2)]);
    assert!(frozen.take_clean().is_empty(), "settled once");
    let picture = read_region(&frozen, &Region::Rect(rect(70, 5, 71, 6))).unwrap();
    assert_eq!(picture.pixel(0, 0), Some([200, 5, 100, 255]));
}

#[test]
fn without_a_pointer_free_picture_the_first_one_stays() {
    use snip_capture::CleanPicture;
    let layout = layout();
    let mut frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    frozen.clean_later(0, None, Duration::ZERO).unwrap();
    assert_eq!(frozen.settle(), vec![MonitorId(1)]);
    let note = frozen.notes()[0];
    assert_eq!(note.clean(), CleanPicture::NotDelivered);
    // A capture with the pointer beats none.
    assert!(note.pointer_in_picture() && !note.pointer_avoided());
    let picture = read_region(&frozen, &Region::Rect(rect(10, 10, 11, 11))).unwrap();
    assert_eq!(picture.pixel(0, 0), Some([10, 10, 50, 255]));
}

/// With the pointer's part told, only that part of the pointer-free picture is copied in:
/// the rest stays as it was at the key (an open menu that closed in between, say).
#[test]
fn only_the_pointers_part_of_the_pointer_free_picture_is_taken() {
    use snip_capture::{CleanFit, CleanPicture};
    let layout = layout();
    let mut frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    // Monitor 2 starts at desktop x 64; the part is in its own pixels. Only the pointer's
    // pixels differ, as in a real pointer-free picture.
    let part = rect(4, 4, 12, 10);
    let clean = clean_inside(&layout, 1, part);
    frozen
        .clean_later_over(1, clean, Duration::ZERO, part)
        .unwrap();
    assert_eq!(frozen.settle(), vec![MonitorId(2)]);
    let note = frozen.notes()[1];
    assert!(matches!(note.clean(), CleanPicture::Replaced(_)));
    assert_eq!(
        note.clean_fit(),
        Some(CleanFit::Pointer([part, Rect::default()]))
    );
    assert!(!note.pointer_in_picture() && note.pointer_avoided());
    let at = |x, y| {
        read_region(&frozen, &Region::Rect(rect(x, y, x + 1, y + 1)))
            .unwrap()
            .pixel(0, 0)
    };
    // Inside the part, its corners included: the pointer-free picture.
    assert_eq!(at(64 + 4, 4), Some([200, 4, 100, 255]));
    assert_eq!(at(64 + 11, 9), Some([200, 9, 100, 255]));
    // Just outside it, and far from it: the first picture, untouched.
    assert_eq!(at(64 + 12, 9), Some([76, 9, 100, 255]));
    assert_eq!(at(64 + 3, 4), Some([67, 4, 100, 255]));
    assert_eq!(at(64 + 30, 20), Some([94, 20, 100, 255]));
    // The other monitor needed nothing.
    assert_eq!(at(10, 10), Some([10, 10, 50, 255]));
}

/// A pointer-free picture that no longer shows what was around the pointer (a launcher
/// window Windows Graphics Capture leaves out, a menu that closed) is not pasted in: the
/// part would show a square of what was behind. The first picture stays, pointer and all.
#[test]
fn a_pointer_free_picture_that_differs_around_the_pointer_is_not_pasted_in() {
    use snip_capture::{CleanFit, CleanPicture};
    let layout = layout();
    let mut frozen = Frozen::from_pictures(&device(), &layout, &pictures(&layout)).unwrap();
    let part = rect(4, 4, 12, 10);
    // Different everywhere, the ring around the part included.
    let clean = clean_pictures(&layout).remove(1);
    frozen
        .clean_later_over(1, clean, Duration::ZERO, part)
        .unwrap();
    assert_eq!(frozen.settle(), vec![MonitorId(2)]);
    let note = frozen.notes()[1];
    assert_eq!(note.clean(), CleanPicture::NotDelivered);
    assert!(matches!(note.clean_fit(), Some(CleanFit::Kept(_))));
    assert!(note.pointer_in_picture() && !note.pointer_avoided());
    let picture = read_region(&frozen, &Region::Rect(rect(64 + 4, 4, 64 + 5, 5))).unwrap();
    assert_eq!(picture.pixel(0, 0), Some([68, 4, 100, 255]));
}
