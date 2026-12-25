//! What a pin's drag, zoom and fade hold its thread for, the window never shown: its own
//! work (the window batch and the composition commit), not the compositor's frame, which
//! only shows on the screen ([`super::window`]'s trace, `SNIP_PIN_FRAME_TRACE`). Run by hand
//! on the graphics card, release; numbers are provisional.

use std::time::Instant;

use snip_geometry::{Bitmap, Point, Size};
use snip_render::{Backend, Renderer};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

use super::{PinManager, PinOptions};

fn lp(p: Point) -> LPARAM {
    LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize)
}

fn timed(hwnd: HWND, msg: u32, wp: usize, p: Point) -> f64 {
    let t = Instant::now();
    // SAFETY: a message to our own hidden window, on its thread.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(lp(p))) };
    t.elapsed().as_secs_f64() * 1000.0
}

fn report(label: &str, mut v: Vec<f64>) {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    eprintln!(
        "MEASURE pin {label} n={n} med_ms={:.3} p95_ms={:.3} max_ms={:.3}",
        v[n / 2],
        v[((n as f64 * 0.95) as usize).min(n - 1)],
        v[n - 1]
    );
}

#[test]
#[ignore = "measure: run by hand on the graphics card"]
fn measure_pin_steps() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    for round in 0..3 {
        for (w, h) in [(1280, 720), (3840, 2160)] {
            let mut pins = PinManager::new(PinOptions {
                show: false,
                animate: Some(true),
            });
            pins.prepare_spare(&renderer);
            let mut b = Bitmap::new(Size { w, h });
            for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px.copy_from_slice(&[(i % 256) as u8, 0x40, 0x80, 0xff]);
            }
            let at = Point { x: 200, y: 150 };
            let t = Instant::now();
            let id = pins.pin_bitmap(&renderer, &b, at).unwrap();
            let made = t.elapsed().as_secs_f64() * 1000.0;
            let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
            let label = format!("{w}x{h} round={round}");
            eprintln!("MEASURE pin {label} made_ms={made:.2}");
            // A drag of 300 moves, 4 px each.
            let grab = Point { x: 40, y: 30 };
            timed(hwnd, WM_LBUTTONDOWN, 1, grab);
            let moves = (1..=300)
                .map(|i| {
                    let p = Point {
                        x: grab.x + (i * 4) % 400,
                        y: grab.y + (i * 3) % 300,
                    };
                    timed(hwnd, WM_MOUSEMOVE, 1, p)
                })
                .collect();
            timed(hwnd, WM_LBUTTONUP, 0, grab);
            report(&format!("{label} drag"), moves);
            // Ctrl+wheel: 10 notches out and in, then in and out.
            let anchor = Point { x: 300, y: 250 };
            let notch = |up: bool, keys: usize| {
                let d: i16 = if up { 120 } else { -120 };
                ((d as u16 as usize) << 16) | keys
            };
            let mut zoom = Vec::new();
            for up in [false, true, true, false] {
                for _ in 0..10 {
                    zoom.push(timed(hwnd, WM_MOUSEWHEEL, notch(up, 0x8), anchor));
                }
            }
            report(&format!("{label} zoom"), zoom);
            // Shift+wheel: the opacity fades down and up again.
            let mut fade = Vec::new();
            for up in [false, true] {
                for _ in 0..8 {
                    fade.push(timed(hwnd, WM_MOUSEWHEEL, notch(up, 0x4), anchor));
                }
            }
            report(&format!("{label} fade"), fade);
            drop(pins);
        }
    }
}

/// Many pins at once: what each one more takes to make, and holds in the process.
#[test]
#[ignore = "measure: run by hand on the graphics card"]
fn measure_many_pins() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut b = Bitmap::new(Size { w: 800, h: 600 });
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i % 256) as u8, 0x40, 0x80, 0xff]);
    }
    for _ in 0..3 {
        let mut pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(true),
        });
        pins.prepare_spare(&renderer);
        let mut before = crate::idle_trim::private_mb().unwrap();
        let mut made = Vec::new();
        for n in 1..=40 {
            let at = Point {
                x: 20 * n,
                y: 15 * n,
            };
            let t = Instant::now();
            let id = pins.pin_bitmap(&renderer, &b, at).unwrap();
            made.push(t.elapsed().as_secs_f64() * 1000.0);
            if n % 10 == 0 {
                let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
                let grab = Point { x: 40, y: 30 };
                timed(hwnd, WM_LBUTTONDOWN, 1, grab);
                let moves = (1..=200)
                    .map(|i| {
                        let p = Point {
                            x: grab.x + (i * 4) % 400,
                            y: grab.y + (i * 3) % 300,
                        };
                        timed(hwnd, WM_MOUSEMOVE, 1, p)
                    })
                    .collect();
                timed(hwnd, WM_LBUTTONUP, 0, grab);
                report(&format!("{n} pins, drag one"), moves);
                let now = crate::idle_trim::private_mb().unwrap();
                eprintln!("MEASURE pins {n}: {:.2} MB each", (now - before) / 10.0);
                before = now;
                report(&format!("{n} pins, made"), std::mem::take(&mut made));
            }
        }
    }
}
