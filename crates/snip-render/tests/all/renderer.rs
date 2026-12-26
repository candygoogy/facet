//! Renderer tests. All but the last run off-screen on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, PointF, Rect, RectF, Size};
use snip_render::{Backend, Painter, Renderer, TextAlign, TextStyle, UI_FONT, assert_picture};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::Interface;

const RED: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];
const GREY: [u8; 4] = [0x80, 0x80, 0x80, 255];

fn rectf(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
    RectF {
        left,
        top,
        right,
        bottom,
    }
}

fn fill_red(r: &Renderer) -> Bitmap {
    let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
    let mut p = t.begin().unwrap();
    p.fill_rect(rectf(0.0, 0.0, 8.0, 8.0), RED);
    p.finish().unwrap();
    t.read_back().unwrap()
}

fn assert_all(b: &Bitmap, px: [u8; 4]) {
    for y in 0..b.size.h {
        for x in 0..b.size.w {
            assert_eq!(b.pixel(x, y), Some(px), "pixel {x},{y}");
        }
    }
}

/// The overlay's marks wait for their frame's drawing alone (in real-use logs:
/// a wait issued after the present ran to its 4 ms limit): the mark left after a painting
/// is waited for once, and a mark not waited for never stands for a later painting.
#[test]
fn a_drawing_marked_is_waited_for_once_and_the_next_painting_drops_its_mark() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
    let limit = std::time::Duration::from_secs(10);
    assert_eq!(t.wait_for_drawn(limit), None, "nothing marked yet");
    let mut p = t.begin().unwrap();
    p.fill_rect(rectf(0.0, 0.0, 8.0, 8.0), RED);
    p.finish().unwrap();
    assert!(t.mark_drawn());
    assert_eq!(t.wait_for_drawn(limit), Some(true));
    assert_eq!(t.wait_for_drawn(limit), None, "taken by the wait");
    assert!(t.mark_drawn());
    let p = t.begin().unwrap();
    p.finish().unwrap();
    assert_eq!(
        t.wait_for_drawn(limit),
        None,
        "dropped by the next painting"
    );
}

/// A window's target ends one event query made with it, again for each mark and wait
/// (making the device's first query on the first visible frame cost ~0.6 ms): every frame's
/// mark is still waited for, and a wait for all the work after it still ends.
#[test]
fn a_window_targets_marks_are_waited_for_frame_after_frame() {
    use snip_render::DIM_DARK_CENTER;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::w;
    let r = Renderer::new(Backend::Software).unwrap();
    // SAFETY: a plain hidden popup of the predefined STATIC class, destroyed below.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("snip-render test"),
            WS_POPUP,
            0,
            0,
            64,
            32,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    let (picture, mut marks, layers) = r
        .for_layered_window(hwnd.0 as isize, DIM_DARK_CENTER)
        .unwrap();
    let limit = Duration::from_secs(10);
    for i in 0..3u8 {
        let mut p = marks.begin().unwrap();
        p.fill_rect(rectf(0.0, 0.0, 64.0, 32.0), [i, 0, 0, 255]);
        p.finish().unwrap();
        assert!(marks.mark_drawn(), "frame {i}");
        marks.present().unwrap();
        assert_eq!(marks.wait_for_drawn(limit), Some(true), "frame {i}");
        assert!(marks.wait_for_gpu(limit), "frame {i}");
    }
    drop((picture, marks, layers));
    // SAFETY: the window was created above on this thread.
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

/// Rect, line, ellipses, a polyline and the text "Aa" at fixed places, on white.
fn paint_primitives(p: &mut Painter<'_>) {
    p.clear(WHITE);
    p.fill_rect(rectf(4.0, 4.0, 28.0, 20.0), RED);
    p.stroke_rect(rectf(36.5, 4.5, 59.5, 19.5), 1.0, [255, 0, 0, 255]);
    p.line(
        PointF { x: 4.0, y: 28.0 },
        PointF { x: 60.0, y: 44.0 },
        2.0,
        [0, 128, 0, 255],
    );
    p.fill_ellipse(PointF { x: 16.0, y: 52.0 }, 10.0, 7.0, [0, 0, 0, 255]);
    p.stroke_ellipse(
        PointF { x: 44.0, y: 52.0 },
        12.0,
        8.0,
        2.0,
        [200, 0, 200, 255],
    );
    p.polyline(
        &[
            PointF { x: 68.0, y: 4.0 },
            PointF { x: 92.0, y: 12.0 },
            PointF { x: 68.0, y: 20.0 },
        ],
        2.0,
        [0, 140, 255, 255],
        false,
    );
    p.opacity(0.5, |p| p.fill_rect(rectf(64.0, 24.0, 92.0, 36.0), RED));
    p.clip(rectf(64.0, 40.0, 78.0, 60.0), |p| {
        p.fill_rect(rectf(60.0, 40.0, 96.0, 60.0), [0, 128, 0, 255]);
    });
    let style = TextStyle {
        family: UI_FONT,
        size: 20.0,
        weight: 400,
        align: TextAlign::Center,
    };
    p.text("Aa", rectf(64.0, 40.0, 96.0, 64.0), &style, [0, 0, 0, 255]);
}

fn primitives() -> Bitmap {
    primitives_on(&Renderer::new(Backend::Software).unwrap())
}

fn primitives_on(r: &Renderer) -> Bitmap {
    let mut t = r.offscreen(Size { w: 96, h: 64 }).unwrap();
    let mut p = t.begin().unwrap();
    paint_primitives(&mut p);
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn primitives_picture() {
    assert_picture("primitives", &primitives());
}

/// Core trims its idle renderer (`trim_idle`): a target and an image made before
/// paint the same after it, and so does a new target.
#[test]
fn a_trimmed_renderer_paints_the_same() {
    let r = Renderer::new(Backend::Software).unwrap();
    let before = primitives_on(&r);
    let mut kept = r.offscreen(Size { w: 96, h: 64 }).unwrap();
    let mut picture = Bitmap::new(Size { w: 8, h: 8 });
    for px in picture.bgra.as_chunks_mut::<4>().0 {
        *px = GREY;
    }
    let image = r.image(&picture).unwrap();
    r.trim_idle(0, true);
    assert_eq!(primitives_on(&r).bgra, before.bgra);
    let mut p = kept.begin().unwrap();
    paint_primitives(&mut p);
    p.finish().unwrap();
    assert_eq!(kept.read_back().unwrap().bgra, before.bgra);
    let mut t = r.offscreen(Size { w: 8, h: 8 }).unwrap();
    let mut p = t.begin().unwrap();
    p.bitmap(
        &image,
        Rect {
            left: 0,
            top: 0,
            right: 8,
            bottom: 8,
        },
        rectf(0.0, 0.0, 8.0, 8.0),
    );
    p.finish().unwrap();
    assert_all(&t.read_back().unwrap(), GREY);
}

/// The video helper's renderer: made on a device made elsewhere, here a fresh
/// software one with Direct2D's BGRA support, it paints on that device, and paints the
/// same picture as a renderer with a device of its own.
#[test]
fn with_device_paints() {
    let mut made = None;
    // SAFETY: every pointer refers to a live local; no adapter, no module.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut made),
            None,
            None,
        )
    }
    .unwrap();
    let device: ID3D11Device = made.unwrap();
    let r = Renderer::with_device(&device).unwrap();
    assert_eq!(
        r.device().as_raw(),
        device.as_raw(),
        "painted on the device given"
    );
    assert_picture("primitives", &primitives_on(&r));
}

/// After a reset, a renderer on the video helper's device makes a device with video support
/// (the player is opened again on it); one of its own still makes a plain one.
#[test]
fn with_device_recovers_with_video_support() {
    let mut made = None;
    // SAFETY: every pointer refers to a live local; no adapter, no module.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut made),
            None,
            None,
        )
    }
    .unwrap();
    let video = |r: &Renderer| {
        // SAFETY: a plain getter on a live device.
        let flags = unsafe { r.device().GetCreationFlags() };
        flags & D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0 != 0
    };
    let r = Renderer::with_device(&made.unwrap()).unwrap();
    r.simulate_device_lost();
    assert!(r.recover_if_lost().unwrap());
    assert!(video(&r), "the new device has no video support");

    let own = Renderer::new(Backend::Software).unwrap();
    own.simulate_device_lost();
    assert!(own.recover_if_lost().unwrap());
    assert!(!video(&own), "Core's device is unchanged");
}

#[test]
fn picture_test_detects_one_pixel() {
    if std::env::var_os("SNIP_BLESS").is_some() {
        // Blessing would store the altered picture as the reference.
        return;
    }
    let mut b = primitives();
    b.bgra[4 * (10 * 96 + 50)] ^= 1;
    let caught = std::panic::catch_unwind(|| assert_picture("primitives", &b));
    assert!(caught.is_err(), "a one-pixel difference was not caught");
}

#[test]
fn recover_after_a_lost_device() {
    let mut r = Renderer::new(Backend::Software).unwrap();
    let mut old = r.offscreen(Size { w: 8, h: 8 }).unwrap();
    r.simulate_device_lost();
    assert!(r.device_lost());
    assert!(old.begin().is_err());
    assert!(r.offscreen(Size { w: 8, h: 8 }).is_err());
    r.recover().unwrap();
    assert!(!r.device_lost());
    assert!(
        old.begin().is_err(),
        "a target of the lost device stays lost"
    );
    assert_all(&fill_red(&r), RED);
}

/// Without a working graphics card, Windows' software renderer is used, at
/// start-up and when the device is made again after a reset.
#[test]
fn a_failing_graphics_card_falls_back_to_the_software_renderer() {
    Renderer::fail_hardware(true);
    let r = Renderer::new(Backend::Hardware).unwrap();
    assert_eq!(r.backend(), Backend::Software);
    assert_all(&fill_red(&r), RED);
    r.simulate_device_lost();
    assert!(r.recover_if_lost().unwrap());
    assert_eq!(r.backend(), Backend::Software);
    assert_all(&fill_red(&r), RED);
    Renderer::fail_hardware(false);
}

/// A 4x2 picture with a different colour in every pixel.
fn pattern() -> Bitmap {
    let mut b = Bitmap::new(Size { w: 4, h: 2 });
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i * 30) as u8, 255 - (i * 20) as u8, (i * 7) as u8, 255]);
    }
    b
}

fn texture(r: &Renderer, b: &Bitmap) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: b.size.w,
        Height: b.size.h,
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
        pSysMem: b.bgra.as_ptr().cast(),
        SysMemPitch: b.size.w * 4,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    // SAFETY: `desc` and `data` describe `b.bgra`, which outlives the call.
    unsafe {
        r.device()
            .CreateTexture2D(&desc, Some(&data), Some(&mut tex))
    }
    .unwrap();
    tex.unwrap()
}

#[test]
fn bitmap_and_device_texture_draw_unchanged() {
    let r = Renderer::new(Backend::Software).unwrap();
    let src = pattern();
    let cpu = r.image(&src).unwrap();
    let gpu = r.texture_image(&texture(&r, &src)).unwrap();
    assert_eq!(gpu.size(), src.size);
    let mut t = r.offscreen(Size { w: 4, h: 4 }).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(WHITE);
    let all = Rect {
        left: 0,
        top: 0,
        right: 4,
        bottom: 2,
    };
    p.bitmap(&cpu, all, rectf(0.0, 0.0, 4.0, 2.0));
    p.bitmap(&gpu, all, rectf(0.0, 2.0, 4.0, 4.0));
    p.finish().unwrap();
    let out = t.read_back().unwrap();
    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(out.pixel(x, y), src.pixel(x, y % 2), "pixel {x},{y}");
        }
    }
}

#[test]
fn hardware_device_is_shared() {
    // Off-screen only: nothing is shown. Falls back to the software renderer without a graphics card.
    let r = Renderer::new(Backend::Hardware).unwrap();
    let _ = r.device();
    assert_all(&fill_red(&r), RED);
}

#[test]
#[ignore = "desktop: shows a window; run with --ignored when the user is away"]
fn window_targets_present() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
        WS_VISIBLE,
    };
    use windows::core::w;
    let r = Renderer::new(Backend::Hardware).unwrap();
    for transparent in [false, true] {
        let ex = if transparent {
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP
        } else {
            WS_EX_TOOLWINDOW
        };
        // SAFETY: a plain popup of the predefined STATIC class, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                w!("STATIC"),
                w!("snip-render test"),
                WS_POPUP | WS_VISIBLE,
                100,
                100,
                200,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let mut t = r.for_paced_window(hwnd.0 as isize, transparent).unwrap();
        let mut p = t.begin().unwrap();
        p.clear([0, 0, 0, 0]);
        p.fill_rect(rectf(10.0, 10.0, 190.0, 90.0), RED);
        p.finish().unwrap();
        t.present().unwrap();
        t.resize(Size { w: 300, h: 150 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(WHITE);
        p.finish().unwrap();
        t.present().unwrap();
        drop(t);
        // SAFETY: the window was created above on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
}

/// A frame presented by parts shows the earlier frame everywhere else: Windows copies it
/// over (flip model with dirty rectangles). A hidden window, never shown; its swap chain
/// gets frames all the same. With two buffers, the frame presented by parts is in the back
/// buffer again two presents later, where it can be read.
#[test]
fn a_frame_presented_by_parts_keeps_the_rest_of_the_frame_before() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::w;
        let r = Renderer::new(Backend::Software).unwrap();
        // SAFETY: a plain hidden popup of the predefined STATIC class, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!("snip-render test"),
                WS_POPUP,
                0,
                0,
                64,
                32,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let mut t = r.for_paced_window(hwnd.0 as isize, true).unwrap();
        assert!(t.can_present_parts());
        const BLUE: [u8; 4] = [255, 0, 0, 255];
        const GREEN: [u8; 4] = [0, 255, 0, 255];
        let frame = |t: &mut snip_render::Target, colour: [u8; 4], part: Option<Rect>| {
            let mut p = t.begin().unwrap();
            match part {
                None => p.fill_rect(rectf(0.0, 0.0, 64.0, 32.0), colour),
                Some(r) => p.fill_rect(
                    rectf(r.left as f32, r.top as f32, r.right as f32, r.bottom as f32),
                    colour,
                ),
            }
            p.finish().unwrap();
            match part {
                None => t.present().unwrap(),
                Some(r) => t.present_parts(&[r]).unwrap(),
            }
        };
        let part = |left, top| Rect {
            left,
            top,
            right: left + 8,
            bottom: top + 8,
        };
        frame(&mut t, RED, None);
        frame(&mut t, BLUE, None);
        // Painted over the buffer that still holds the red frame.
        frame(&mut t, GREEN, Some(part(4, 4)));
        frame(&mut t, GREEN, Some(part(40, 20)));
        // The back buffer is the third frame's again.
        let b = t.read_back().unwrap();
        drop(t);
        // SAFETY: the window was created above on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        tx.send(b).unwrap();
    });
    let b = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the swap chain took the frames");
    assert_eq!(b.pixel(6, 6), Some([0, 255, 0, 255]), "the part");
    assert_eq!(
        b.pixel(30, 2),
        Some([255, 0, 0, 255]),
        "copied from the frame before"
    );
    assert_eq!(
        b.pixel(60, 30),
        Some([255, 0, 0, 255]),
        "copied from the frame before"
    );
    // The fourth frame's part is not in this buffer.
    assert_eq!(b.pixel(42, 22), Some([255, 0, 0, 255]));
}

/// A layered window's picture is a DirectComposition surface: painted and shown (a commit)
/// like any target, resized, with no frame statistics, no parts and no read-back. A hidden
/// window, never shown.
#[test]
fn a_layered_windows_picture_is_a_surface() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::w;
        let r = Renderer::new(Backend::Software).unwrap();
        // SAFETY: a plain hidden popup of the predefined STATIC class, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!("snip-render test"),
                WS_POPUP,
                0,
                0,
                64,
                32,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let (mut picture, _marks, layers) = r.for_layered_window(hwnd.0 as isize, 0.5).unwrap();
        assert_eq!(picture.size(), Size { w: 64, h: 32 });
        for size in [Size { w: 64, h: 32 }, Size { w: 80, h: 40 }] {
            picture.resize(size).unwrap();
            let mut p = picture.begin().unwrap();
            p.clear(WHITE);
            p.clip(rectf(4.0, 4.0, 20.0, 20.0), |p| {
                p.fill_rect(rectf(0.0, 0.0, 80.0, 40.0), RED);
            });
            p.finish().unwrap();
            picture.present().unwrap();
            layers.commit().unwrap();
        }
        assert_eq!(picture.size(), Size { w: 80, h: 40 });
        assert!(picture.frame_waitable().is_none());
        let surface = picture.is_surface();
        assert!(picture.swap_sample().is_none() && picture.last_frame_shown().is_none());
        assert!(picture.read_back().is_err() && picture.start_read_back(None).is_err());
        assert!(!picture.can_present_parts());
        let part = Rect {
            left: 0,
            top: 0,
            right: 8,
            bottom: 8,
        };
        assert!(picture.present_parts(&[part]).is_err());
        drop((picture, _marks, layers));
        // SAFETY: the window was created above on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        tx.send(surface).unwrap();
    });
    let surface = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the layers were made and painted");
    assert!(surface);
}

/// The overlay's dim and marks fade in DirectComposition's multiply mode (no off-screen
/// pass): their device is a version 2 one, so the `IDCompositionVisual2` cast succeeds.
#[test]
fn layers_fade_in_multiply_mode() {
    use snip_render::DIM_DARK_CENTER;
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::w;
        let r = Renderer::new(Backend::Software).unwrap();
        // SAFETY: a plain hidden popup of the predefined STATIC class, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!("snip-render test"),
                WS_POPUP,
                0,
                0,
                64,
                32,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let (picture, marks, layers) = r
            .for_layered_window(hwnd.0 as isize, DIM_DARK_CENTER)
            .unwrap();
        let multiplies = layers.multiplies();
        drop((picture, marks, layers));
        // SAFETY: the window was created above on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        tx.send(multiplies).unwrap();
    });
    let multiplies = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the layers were made");
    assert!(
        multiplies,
        "the dim and marks visuals take the multiply mode"
    );
}

/// Studio Vignette layers set bands, switch cached dark/light surfaces, resize the
/// monitor transform, and clear bands cleanly on a hidden window.
#[test]
fn layers_vignette_bands_theme_and_size_commit_cleanly() {
    use snip_render::DIM_DARK_CENTER;
    use std::sync::mpsc;
    use std::time::Duration;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::w;
        let r = Renderer::new(Backend::Software).unwrap();
        // SAFETY: a plain hidden popup of the predefined STATIC class, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!("snip-render test"),
                WS_POPUP,
                0,
                0,
                64,
                32,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let (_picture, _marks, layers) = r
            .for_layered_window(hwnd.0 as isize, DIM_DARK_CENTER)
            .unwrap();
        let bands = [
            Rect {
                left: 0,
                top: 0,
                right: 64,
                bottom: 8,
            },
            Rect {
                left: 0,
                top: 24,
                right: 64,
                bottom: 32,
            },
            Rect {
                left: 0,
                top: 8,
                right: 16,
                bottom: 24,
            },
            Rect::default(),
        ];
        layers.set_bands(Some(&bands)).unwrap();
        assert_eq!(
            layers.bands(),
            [Some(bands[0]), Some(bands[1]), Some(bands[2]), None]
        );
        layers.commit().unwrap();
        assert!(!layers.set_dim_theme(true).unwrap());
        assert!(layers.set_dim_theme(false).unwrap());
        assert!(!layers.set_dim_theme(false).unwrap());
        layers.set_dim_size(Size { w: 128, h: 64 }).unwrap();
        layers.commit().unwrap();
        layers.set_bands(None).unwrap();
        assert_eq!(layers.bands(), [None; 4]);
        layers.commit().unwrap();
        drop((_picture, _marks, layers));
        // SAFETY: the window was created above on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        tx.send(()).unwrap();
    });
    rx.recv_timeout(Duration::from_secs(20))
        .expect("layers vignette test finished");
}

/// The device's GPU priority can be raised without administrator rights, and put back.
#[test]
fn gpu_priority_rises_and_comes_back() {
    let r = Renderer::new(Backend::Hardware).unwrap();
    let before = r.gpu_priority().unwrap();
    assert_eq!(before, 0, "normal at start");
    let raised = (1..=7).rev().find(|p| r.set_gpu_priority(*p));
    println!("GPU priority accepted: {raised:?}");
    if let Some(p) = raised {
        assert_eq!(r.gpu_priority(), Some(p));
    }
    assert!(!r.set_gpu_priority(8), "out of the documented range");
    assert!(r.set_gpu_priority(before));
    assert_eq!(r.gpu_priority(), Some(before));
}

#[test]
fn a_dashed_rectangle_starts_a_dash_at_every_corner() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 64, h: 48 }).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([0, 0, 0, 0]);
    // A 1-pixel line around the pixels (10, 10) to (50, 30): 3 on, 2 off.
    let dashes = snip_render::Dashes {
        dash: 3.0,
        gap: 2.0,
        offset: 0.0,
    };
    p.stroke_rect_dashed(rectf(10.5, 10.5, 50.5, 30.5), 1.0, dashes, WHITE);
    p.finish().unwrap();
    let b = t.read_back().unwrap();
    let on = |x: u32, y: u32| b.pixel(x, y) == Some(WHITE);
    let off = |x: u32, y: u32| b.pixel(x, y) == Some([0, 0, 0, 0]);
    // The top, rightwards from its left corner.
    assert!((10..13).all(|x| on(x, 10)) && off(13, 10) && off(14, 10) && on(15, 10));
    // The right edge, down from its top corner.
    assert!((10..13).all(|y| on(50, y)) && off(50, 13) && off(50, 14) && on(50, 15));
    // The bottom, leftwards from its right corner.
    assert!((48..51).all(|x| on(x, 30)) && off(47, 30) && off(46, 30) && on(45, 30));
    // The left edge, up from its bottom corner.
    assert!((28..31).all(|y| on(10, y)) && off(10, 27) && off(10, 26) && on(10, 25));
    // Nothing inside or outside the line.
    assert!(off(11, 11) && off(30, 20) && off(9, 10) && off(51, 30));
}

#[test]
fn text_outside_the_clip_is_skipped_and_text_drawn_again_is_the_same() {
    let r = Renderer::new(Backend::Software).unwrap();
    let style = TextStyle {
        family: UI_FONT,
        size: 16.0,
        weight: 400,
        align: TextAlign::Start,
    };
    let draw = |clip: RectF| {
        let mut t = r.offscreen(Size { w: 64, h: 32 }).unwrap();
        let mut p = t.begin().unwrap();
        p.clear(WHITE);
        p.clip(clip, |p| {
            // Twice: the second time from the layout kept the first.
            for _ in 0..2 {
                p.text("Aa", rectf(4.0, 4.0, 40.0, 28.0), &style, [0, 0, 0, 255]);
            }
        });
        p.finish().unwrap();
        t.read_back().unwrap()
    };
    let shown = draw(rectf(0.0, 0.0, 64.0, 32.0));
    assert!((0..64).any(|x| (0..32).any(|y| shown.pixel(x, y) != Some(WHITE))));
    assert_all(&draw(rectf(60.0, 0.0, 64.0, 32.0)), WHITE);
}

/// A 4K read-back is copied out of the mapped staging texture on the copy thread, with the
/// pixels the waited read-back gives, transparent and translucent ones too. Reusing its
/// texture before the copy thread is done with it stops that copy and lets go of the
/// texture first: the next read-back in it gives the new pixels.
#[test]
fn a_large_read_back_is_copied_off_this_thread_and_can_be_cut_short() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut t = r.offscreen(Size { w: 3840, h: 2160 }).unwrap();
    let mut paint = |colour: [u8; 4]| {
        let mut p = t.begin().unwrap();
        p.clear([0, 0, 0, 0]);
        p.fill_rect(rectf(0.0, 0.0, 1920.0, 2160.0), colour);
        p.fill_rect(rectf(1920.0, 0.0, 3840.0, 1080.0), [0, 0, 255, 128]);
        p.finish().unwrap();
        let expected = t.read_back().unwrap();
        (t.start_read_back(None).unwrap(), expected)
    };
    let (mut first, expected) = paint(RED);
    // Where the copy ran is told by the thread that is woken once it is done: the copy
    // thread can finish before `poll` returns, so `copying` may never be seen true.
    let (on, woken_on) = std::sync::mpsc::channel();
    first.wake_with(std::sync::Arc::new(move || {
        let _ = on.send(std::thread::current().name().map(str::to_owned));
    }));
    let deadline = Instant::now() + Duration::from_secs(10);
    let got = loop {
        if let Some(b) = first.poll().unwrap() {
            break b;
        }
        assert!(Instant::now() < deadline, "the read-back never came");
        std::thread::sleep(Duration::from_millis(1));
    };
    let woken_on = woken_on
        .recv_timeout(Duration::from_secs(10))
        .ok()
        .flatten();
    assert_eq!(
        woken_on.as_deref(),
        Some("snip-copy"),
        "copied on the copy thread"
    );
    assert_eq!(got.pixel(3000, 2000), Some([0, 0, 0, 0]));
    assert!(got == expected, "the same pixels as a waited read-back");
    drop(first);

    // The copy thread is kept busy, so this copy is still waiting for it when the texture is
    // reused: it is stopped before it runs, however fast the machine copies.
    let (go, hold) = std::sync::mpsc::channel::<()>();
    let busy = snip_win::copy_off_thread(
        move |_: &std::sync::atomic::AtomicBool| {
            let _ = hold.recv();
        },
        None,
    );
    let (mut cut_short, _) = paint(GREY);
    while !cut_short.copying() {
        assert!(
            cut_short.poll().unwrap().is_none(),
            "came back before it was cut short"
        );
        assert!(Instant::now() < deadline, "never handed to the copy thread");
    }
    let mut p = t.begin().unwrap();
    p.clear([0, 0, 0, 0]);
    p.fill_rect(rectf(0.0, 0.0, 3840.0, 2160.0), WHITE);
    p.finish().unwrap();
    let mut again = t.start_read_back(Some(cut_short)).unwrap();
    assert_eq!(r.staging_textures(), 1, "its texture reused");
    go.send(()).unwrap();
    drop(busy);
    let got = again.wait().unwrap().unwrap();
    assert_all_fast(&got, WHITE);
}

fn assert_all_fast(b: &Bitmap, px: [u8; 4]) {
    assert!(
        b.bgra.as_chunks::<4>().0.iter().all(|p| *p == px),
        "every pixel {px:?}"
    );
}

/// How many references `device` has: its count goes back to where it was once all that was
/// made on it is let go.
fn references(device: &ID3D11Device) -> u32 {
    let raw = device.as_raw();
    // SAFETY: the raw pointer is `device`'s, alive for the whole call; the reference added is
    // given back at once.
    unsafe {
        let unknown = windows::core::IUnknown::from_raw_borrowed(&raw).unwrap();
        (Interface::vtable(unknown).AddRef)(unknown.as_raw());
        (Interface::vtable(unknown).Release)(unknown.as_raw())
    }
}

/// A hidden popup of the predefined STATIC class, for a composition target.
fn hidden_window(w: i32, h: i32) -> windows::Win32::Foundation::HWND {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::w;
    // SAFETY: a plain call; the caller destroys the window on this thread.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            w!("STATIC"),
            w!("snip-render test"),
            WS_POPUP,
            0,
            0,
            w,
            h,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap()
}

/// Runs `round` again and again on one renderer: the device must not be held by more after
/// it than after the first, which makes what the renderer keeps.
fn nothing_stays(what: &str, mut round: impl FnMut(&Renderer)) {
    let r = Renderer::new(Backend::Software).unwrap();
    let device = r.device();
    round(&r);
    // The compositor lets go a moment after the last commit.
    std::thread::sleep(Duration::from_millis(200));
    let kept = references(&device);
    for _ in 0..3 {
        round(&r);
    }
    let end = Instant::now() + Duration::from_secs(5);
    while references(&device) > kept && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left = references(&device);
    assert!(
        left <= kept,
        "{what}: {kept} references after one, {left} after four"
    );
}

/// A window's composition objects are all given back with it, in whatever order its owner
/// drops them. DirectComposition keeps a window's surfaces, and through them the device, for
/// good when its target goes before the last surface or visual: every overlay window made
/// again, and every pin closed, kept its picture's graphics memory until the app ended.
#[test]
fn a_closed_windows_surfaces_are_given_back() {
    use snip_render::{ChromeLook, DIM_DARK_CENTER, SelectionLineView};
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    let size = Size { w: 640, h: 360 };
    let whole = Rect {
        left: 0,
        top: 0,
        right: 640,
        bottom: 360,
    };
    let paint = |t: &mut snip_render::Target| {
        let mut p = t.begin().unwrap();
        p.clear(RED);
        p.finish().unwrap();
        t.present().unwrap();
    };
    for layers_first in [true, false] {
        let what = format!("an overlay window, its layers first: {layers_first}");
        nothing_stays(&what, |r| {
            let (hwnd, below) = (hidden_window(640, 360), hidden_window(640, 1));
            let (mut picture, marks, layers) = r
                .for_layered_window(hwnd.0 as isize, DIM_DARK_CENTER)
                .unwrap();
            layers.make_strip(below.0 as isize).unwrap();
            layers.set_bands(Some(&[whole; 4])).unwrap();
            layers.mirror_strip().unwrap();
            let mut line = r.zone_line(&layers).unwrap();
            line.paint(r, &layers, 100, 0.4, true).unwrap();
            let mut selection = r.selection_line(&layers).unwrap();
            let view = SelectionLineView {
                rect: Rect {
                    left: 100,
                    top: 100,
                    right: 300,
                    bottom: 200,
                },
                handles: true,
                thin: false,
                shadow: true,
                gap: 1.0,
                step: 0.0,
                outline_opacity: 1.0,
                handle_grow: 1.0,
                handle_opacity: 1.0,
                snap: None,
            };
            selection
                .paint(r, &layers, &view, 100, 0.4, true, size)
                .unwrap();
            let hint = r.hint_layer(&layers).unwrap();
            paint(&mut picture);
            layers.commit().unwrap();
            // As the overlay does: the lines and the hint go last, after the windows.
            let rest = if layers_first {
                drop(layers);
                drop((marks, picture));
                None
            } else {
                drop((picture, marks));
                Some(layers)
            };
            // SAFETY: both windows were made above on this thread.
            unsafe {
                DestroyWindow(below).unwrap();
                DestroyWindow(hwnd).unwrap();
            }
            drop((line, selection, hint, rest));
        });
    }
    for layer_first in [true, false] {
        let what = format!("a pin, its layer first: {layer_first}");
        nothing_stays(&what, |r| {
            let (hwnd, around) = (hidden_window(640, 360), hidden_window(700, 420));
            let layer = r.for_pin_window(hwnd.0 as isize).unwrap();
            let look = ChromeLook {
                dark: true,
                accent: RED,
                on_accent: WHITE,
                high_contrast: false,
                animate: true,
            };
            let chrome = r.pin_chrome(&layer, around.0 as isize, 100, look).unwrap();
            let mut picture = r.pin_picture(&layer, size).unwrap();
            paint(&mut picture);
            if layer_first {
                drop(layer);
                drop((picture, chrome));
            } else {
                drop((chrome, picture));
                drop(layer);
            }
            // SAFETY: both windows were made above on this thread.
            unsafe {
                DestroyWindow(around).unwrap();
                DestroyWindow(hwnd).unwrap();
            }
        });
    }
    nothing_stays("a transparent window with a dot", |r| {
        let hwnd = hidden_window(640, 360);
        let mut t = r.for_paced_window(hwnd.0 as isize, true).unwrap();
        let dot = snip_render::Dot {
            centre: PointF { x: 50.0, y: 50.0 },
            radius: 5.0,
            colour: RED,
            halo_radius: 10.0,
            halo_colour: RED,
            opacity: snip_render::DotOpacity::Held(1.0),
        };
        assert!(t.show_dot(Some(&dot)).unwrap());
        paint(&mut t);
        drop(t);
        // SAFETY: the window was made above on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    });
}
