//! Window lifetime and memory use after closing pins.

use std::time::Instant;

use snip_geometry::{Bitmap, Point, Size};
use snip_render::{Backend, Renderer};

use super::{PinManager, PinOptions};

/// A capture pin that closes before the next spare was prepared keeps its window.
/// Closing it later destroys it. Compare each after the compositor has let go, with
/// and without the fade, on the same renderer. No overlay or PNG worker here.
#[test]
#[ignore = "measure: checks memory and GPU references after closing pins. Run `cargo test -p snip-core --lib pin::measure::measure_closed_pins -- --ignored --exact --nocapture`"]
fn measure_closed_pins() {
    use std::time::Duration;

    use snip_geometry::{Rect, Region};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
    use windows::core::{IUnknown, Interface};

    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let device = renderer.device();
    let report = |animate, reuse, round| {
        // SAFETY: the device lives through both calls. Return the extra count at once.
        let refs = unsafe {
            let raw = device.as_raw();
            let d = IUnknown::from_raw_borrowed(&raw).unwrap();
            (Interface::vtable(d).AddRef)(d.as_raw());
            (Interface::vtable(d).Release)(d.as_raw())
        };
        let mb = crate::idle_trim::private_mb().unwrap();
        eprintln!(
            "MEASURE closed pins animate={animate} reuse={reuse} round={round} refs={refs} private_mib={mb:.1}"
        );
    };
    let mut b = Bitmap::new(Size { w: 400, h: 300 });
    b.bgra.fill(255);
    let image = renderer.image(&b).unwrap();
    let at = Point { x: 100, y: 100 };
    let region = Region::Rect(Rect {
        left: at.x,
        top: at.y,
        right: at.x + 400,
        bottom: at.y + 300,
    });
    for (animate, reuse) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(animate),
        });
        pins.prepare_spare(&renderer);
        assert!(pins.spare.is_some());
        report(animate, reuse, 0);
        for round in 1..=12 {
            let id = pins
                .pin(&renderer, &[(&image, at)], None, &region, &[])
                .unwrap();
            let state = &pins.find(id).unwrap().window.state;
            assert!(state.chrome.borrow().is_some(), "missing pin frame");
            let window = std::rc::Rc::downgrade(state);
            if !reuse {
                pins.prepare_spare(&renderer);
                assert!(pins.spare.is_some());
            }
            pins.close(id);
            let start = Instant::now();
            let mut msg = MSG::default();
            while pins.count() > 0 {
                // SAFETY: only this thread's messages, including the end of the fade.
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    // SAFETY: the message came from PeekMessageW.
                    unsafe { DispatchMessageW(&msg) };
                }
                pins.take_events();
                assert!(start.elapsed() < Duration::from_secs(3), "pin never closed");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!pins.take_failed());
            assert_eq!(window.upgrade().is_some(), reuse, "closed pin window");
            assert!(pins.spare.is_some());
            renderer.trim_idle(0, true);
            // Give the compositor several frames to retire the last surface.
            std::thread::sleep(Duration::from_millis(200));
            report(animate, reuse, round);
        }
        drop(pins);
        renderer.trim_idle(0, true);
        std::thread::sleep(Duration::from_millis(400));
        report(animate, reuse, -1);
    }
}
