//! The list of graphics cards, asked for ahead of the program's own graphics device.

use std::sync::mpsc::{Sender, channel};

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory6,
};

/// Keeps what [`list_graphics_ahead`] made until dropped, which waits for nothing.
pub struct GraphicsAhead(
    #[expect(dead_code, reason = "dropping the sender releases the waiting thread")]
    Option<Sender<()>>,
);

/// Asks Windows for the graphics cards (a DXGI factory) on a thread of its own: the first
/// time in a process that takes 10 to 15 ms, and a window library then asks for it on the UI
/// thread before its first window. While this answer is kept, that costs next to nothing.
/// Drop it once the library has its graphics device. A call that fails changes nothing: the
/// library's own reports it.
///
/// Nothing more is done ahead, on purpose (measured 2026-12-30, Radeon RX 9070 XT): with a
/// Direct3D device made here too, the two wait for each other in the driver and the window
/// comes later, and the shell's drag-and-drop helper or the fonts loaded here gain nothing.
pub fn list_graphics_ahead() -> GraphicsAhead {
    keep_while_wanted(list_graphics_cards)
}

/// Runs `make` on a thread of its own, which keeps what it made until the answer is dropped.
fn keep_while_wanted<T>(make: impl FnOnce() -> T + Send + 'static) -> GraphicsAhead {
    let (keep, dropped) = channel::<()>();
    let thread = std::thread::Builder::new()
        .name("graphics-ahead".into())
        .spawn(move || {
            let made = make();
            // Nothing is ever sent: this ends when the answer is dropped.
            let _ = dropped.recv();
            drop(made);
        });
    GraphicsAhead(thread.is_ok().then_some(keep))
}

fn list_graphics_cards() -> windows::core::Result<(IDXGIFactory6, IDXGIAdapter)> {
    // SAFETY: plain calls any thread may make; the factory outlives the call made on it.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS::default())?;
        let first = factory.EnumAdapters(0)?;
        Ok((factory, first))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    use super::*;

    #[test]
    fn what_was_made_is_kept_until_the_answer_is_dropped() {
        let (made, told) = channel();
        let (gone, dropped) = channel::<()>();
        let ahead = keep_while_wanted(move || {
            let _ = made.send(());
            gone
        });
        told.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            dropped.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Timeout)
        );
        drop(ahead);
        assert_eq!(
            dropped.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected)
        );
    }
}
