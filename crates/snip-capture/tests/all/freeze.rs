//! Desktop tests. Each covers every monitor with a test pattern before anything captures, so
//! only the pattern is ever frozen; frozen pictures stay in graphics memory and are dropped.
//! Window titles from `window_snapshot` are never printed.
//!
//! Run only when nobody is using the screen: `cargo test -p snip-capture -- --ignored`.

// The helpers below are test code too, outside `#[test]` functions.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use snip_capture::{Method, freeze, freeze_with, read_region, window_snapshot};
use snip_geometry::{Bitmap, Layout, Rect, Region};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint, PAINTSTRUCT,
    SetDIBitsToDevice,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, IDC_ARROW, LoadCursorW, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, SetCursorPos, WM_CLOSE, WM_DESTROY, WM_PAINT,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

#[cfg(feature = "test-support")]
mod memory;

/// One desktop test at a time: they share the screen.
static DESKTOP: Mutex<()> = Mutex::new(());

/// The test pattern: B = x & 255, G = y & 255, R = ((x >> 8) << 4) | (y >> 8), A = 255.
fn pattern_pixel(x: u32, y: u32) -> [u8; 4] {
    [
        (x & 255) as u8,
        (y & 255) as u8,
        (((x >> 8) << 4) | (y >> 8)) as u8,
        255,
    ]
}

thread_local! {
    /// The pattern window's pixels (top-down BGRA) and size, on its own thread.
    static PIXELS: RefCell<(Vec<u8>, i32, i32)> = const { RefCell::new((Vec::new(), 0, 0)) };
}

/// A borderless topmost window over the whole virtual desktop that paints the pattern,
/// relative to its own top-left corner. Closed on drop.
struct Pattern {
    hwnd: isize,
    bounds: Rect,
    thread: Option<JoinHandle<()>>,
}

impl Pattern {
    fn show(layout: &Layout) -> Pattern {
        let bounds = layout.virtual_bounds();
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            let (w, h) = (bounds.width(), bounds.height());
            let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
            for y in 0..h {
                for x in 0..w {
                    pixels.extend_from_slice(&pattern_pixel(x, y));
                }
            }
            PIXELS.with(|p| *p.borrow_mut() = (pixels, w as i32, h as i32));
            // SAFETY: the class name is a static string; the window procedure is below.
            let hwnd = unsafe {
                let module = GetModuleHandleW(None).unwrap();
                let class = WNDCLASSW {
                    lpfnWndProc: Some(pattern_proc),
                    hInstance: module.into(),
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
                    lpszClassName: w!("snip-capture-test-pattern"),
                    ..Default::default()
                };
                RegisterClassW(&class);
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    w!("snip-capture-test-pattern"),
                    w!("snip-capture-test-pattern"),
                    WS_POPUP | WS_VISIBLE,
                    bounds.left,
                    bounds.top,
                    w as i32,
                    h as i32,
                    None,
                    None,
                    Some(module.into()),
                    None,
                )
                .unwrap()
            };
            tx.send(hwnd.0 as isize).unwrap();
            let mut msg = MSG::default();
            // SAFETY: a plain message loop on this thread; it ends on WM_QUIT.
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }
            }
        });
        let hwnd = rx.recv().unwrap();
        // Time to paint and for the compositor to show it.
        thread::sleep(Duration::from_millis(500));
        Pattern {
            hwnd,
            bounds,
            thread: Some(thread),
        }
    }
}

impl Drop for Pattern {
    fn drop(&mut self) {
        // SAFETY: the window belongs to this test; closing it ends its thread's loop.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe extern "system" fn pattern_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            PIXELS.with(|p| {
                let (pixels, w, hgt) = &*p.borrow();
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: *w,
                        biHeight: -*hgt,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: `pixels` holds w * hgt 32-bit pixels as `info` describes.
                unsafe {
                    let dc = BeginPaint(h, &mut ps);
                    SetDIBitsToDevice(
                        dc,
                        0,
                        0,
                        *w as u32,
                        *hgt as u32,
                        0,
                        0,
                        0,
                        *hgt as u32,
                        pixels.as_ptr().cast(),
                        &info,
                        DIB_RGB_COLORS,
                    );
                    let _ = EndPaint(h, &ps);
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: plain call on the window's own thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn setup() -> Layout {
    snip_win::set_dpi_awareness().unwrap();
    snip_win::monitors().unwrap()
}

fn device() -> ID3D11Device {
    let mut device = None;
    // SAFETY: the out pointer is valid; no adapter means the default one.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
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

/// `Rect{100,100,500,400}` on the first monitor.
fn region_on_first_monitor(layout: &Layout) -> Rect {
    let m = layout.monitors()[0].bounds;
    Rect {
        left: 100,
        top: 100,
        right: 500,
        bottom: 400,
    }
    .translate(m.left, m.top)
}

/// Every pixel of `b`, read from `region`, is the pattern. Pixel values are not printed.
fn assert_pattern(b: &Bitmap, region: Rect, pattern: &Pattern) {
    assert_eq!(b.size, region.size());
    for y in 0..b.size.h {
        for x in 0..b.size.w {
            let px = (region.left - pattern.bounds.left) as u32 + x;
            let py = (region.top - pattern.bounds.top) as u32 + y;
            assert!(
                b.pixel(x, y) == Some(pattern_pixel(px, py)),
                "pixel {x},{y} is not the pattern"
            );
        }
    }
}

#[test]
#[ignore = "desktop: captures the screen; run with --ignored when the user is away"]
fn frozen_region_equals_the_pattern() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let layout = setup();
    let pattern = Pattern::show(&layout);
    let frozen = freeze(&device(), &layout).unwrap();
    let region = region_on_first_monitor(&layout);
    let b = read_region(&frozen, &Region::Rect(region)).unwrap();
    assert_pattern(&b, region, &pattern);
}

#[test]
#[ignore = "desktop: captures the screen; run with --ignored when the user is away"]
fn window_snapshot_lists_the_pattern_window() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let layout = setup();
    let pattern = Pattern::show(&layout);
    let windows = window_snapshot();
    let found = windows
        .iter()
        .any(|w| w.id == pattern.hwnd as u64 && w.bounds == pattern.bounds);
    assert!(found, "the pattern window is missing or has other bounds");
}

#[test]
#[ignore = "desktop: captures the screen; run with --ignored when the user is away"]
fn pointer_is_not_in_the_picture() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let layout = setup();
    let pattern = Pattern::show(&layout);
    let m = layout.monitors()[0].bounds;
    // SAFETY: plain call.
    unsafe { SetCursorPos(m.left + 300, m.top + 250) }.unwrap();
    thread::sleep(Duration::from_millis(100));
    let frozen = freeze(&device(), &layout).unwrap();
    let region = region_on_first_monitor(&layout);
    let b = read_region(&frozen, &Region::Rect(region)).unwrap();
    assert_pattern(&b, region, &pattern);
}

#[test]
#[ignore = "desktop: captures the screen; run with --ignored when the user is away"]
fn screenshot_pointer_matches_windows_before_and_after_cleaning() {
    use snip_capture::{FreezeOptions, WarmDuplication, freeze_quick, start_read_without_pointer};
    use windows::Win32::Graphics::Direct3D11::ID3D11Multithread;
    use windows::core::Interface;

    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let layout = setup();
    let pattern = Pattern::show(&layout);
    let device = device();
    let mt: ID3D11Multithread = device.cast().unwrap();
    // SAFETY: enable the same protected immediate context the renderer uses.
    let _ = unsafe { mt.SetMultithreadProtected(true) };
    let state = snip_win::cursor_state().expect("a visible pointer on the test pattern");
    let image = state.copy_image().expect("visible pointer with a shape");
    let tip = snip_geometry::Point {
        x: state.x,
        y: state.y,
    };
    let monitor = layout.monitor_at(tip).unwrap();
    let part = image.bounds().intersect(&monitor.bounds).unwrap();
    let region = Region::Rect(part);
    let different = |a: &Bitmap, b: &Bitmap| {
        assert_eq!(a.size, b.size);
        a.bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.bgra.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count()
    };
    let mut results = Vec::new();
    for warm in [false, true] {
        let sessions = warm.then(|| {
            let mut s = WarmDuplication::make(&device, &layout);
            s.make_pictures(&layout);
            s
        });
        let mut f = freeze_quick(
            &device,
            &layout,
            sessions,
            FreezeOptions {
                defer_clean: true,
                pointer: true,
            },
        )
        .unwrap();
        let note = f
            .notes()
            .into_iter()
            .find(|n| n.monitor == monitor.id)
            .unwrap();
        let preview = read_region(&f, &region).unwrap();
        f.settle();
        let shown = read_region(&f, &region).unwrap();
        let clean = start_read_without_pointer(&f, &region)
            .unwrap()
            .wait()
            .unwrap()
            .bitmap;
        let mut expected = clean.clone();
        assert!(image.draw(part, &mut expected.bgra));
        assert!(
            snip_win::cursor_state() == Some(state),
            "keep the pointer still during the check"
        );
        let changed = different(&shown, &clean);
        let wrong = different(&shown, &expected);
        let flicker = different(&preview, &shown);
        let max_error = shown
            .bgra
            .iter()
            .zip(&expected.bgra)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        let mut pattern_errors = 0;
        for (i, &pixel) in clean.bgra.as_chunks::<4>().0.iter().enumerate() {
            let x = (part.left - pattern.bounds.left) as u32 + i as u32 % part.width();
            let y = (part.top - pattern.bounds.top) as u32 + i as u32 / part.width();
            pattern_errors += usize::from(pixel != pattern_pixel(x, y));
        }
        f.show_pointer(false);
        let hide = different(&read_region(&f, &region).unwrap(), &clean);
        f.show_pointer(true);
        let restore = different(&read_region(&f, &region).unwrap(), &shown);
        // Report counts only. No desktop bytes, cursor handles or positions.
        eprintln!(
            "POINTER warm={warm} scale={} hdr={} changed={changed} wrong={wrong} flicker={flicker} \
             method={:?} updated_separate={:?} embedded={} expected={} max_error={max_error} \
             pattern_errors={pattern_errors} hide={hide} restore={restore}",
            monitor.scale_percent,
            monitor.hdr,
            note.method,
            note.duplication_pointer.map(|p| (p.updated, p.separate)),
            note.pointer_in_picture(),
            different(&clean, &expected)
        );
        results.push([changed, wrong, flicker, hide, restore, pattern_errors]);
    }
    // Both cold and warm counts matter even when the first one fails.
    for counts in results {
        assert_pointer_result(counts, monitor.hdr);
    }
}

fn assert_pointer_result(
    [changed, wrong, flicker, hide, restore, pattern_errors]: [usize; 6],
    hdr: bool,
) {
    assert!(changed > 0, "pointer missing or no clean pixels available");
    assert_eq!(wrong, 0, "the pointer differs from DrawIconEx");
    assert_eq!(flicker, 0, "the pointer changed after the first frame");
    assert_eq!(hide, 0, "hiding did not restore the clean picture");
    assert_eq!(restore, 0, "showing did not restore the same pointer");
    if !hdr {
        assert_eq!(
            pattern_errors, 0,
            "pointer-free SDR pixels differ from the pattern"
        );
    }
}

#[test]
#[should_panic(expected = "pointer-free SDR pixels differ from the pattern")]
fn an_opaque_pointer_cannot_hide_a_bad_background_in_the_fixture() {
    // DrawIconEx covers the wrong pixel. Hide and restore are consistent with
    // the same bad background. Only the independent pattern catches it.
    assert_pointer_result([1, 0, 0, 0, 0, 1], false);
}

#[test]
#[ignore = "desktop: captures the screen; run with --ignored when the user is away"]
fn fallbacks_give_the_same_pixels() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let layout = setup();
    let pattern = Pattern::show(&layout);
    let device = device();
    let r = region_on_first_monitor(&layout);
    let region = Region::Rect(r);
    let cases: [(&[Method], Method); 3] = [
        (&Method::ALL, Method::Duplication),
        (
            &[Method::GraphicsCapture, Method::ScreenCopy],
            Method::GraphicsCapture,
        ),
        (&[Method::ScreenCopy], Method::ScreenCopy),
    ];
    let mut pictures = Vec::new();
    for (allowed, expected) in cases {
        let frozen = freeze_with(&device, &layout, allowed).unwrap();
        assert_eq!(frozen.method(), expected);
        pictures.push(read_region(&frozen, &region).unwrap());
    }
    assert_pattern(&pictures[0], r, &pattern);
    assert!(pictures[1] == pictures[0], "Graphics Capture differs");
    assert!(pictures[2] == pictures[0], "screen copy differs");
}
