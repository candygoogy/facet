//! Small Windows helpers the overlay, editor and corner card windows share: the point in a
//! mouse message, a key's state, and the text actions' calls out of the window.

use snip_geometry::Point;
use snip_render::{Control, ControlId, ControlState, Flyout, FlyoutKind};
use std::mem::{Discriminant, discriminant};
use std::sync::{Arc, OnceLock};
use tracing::warn;
use windows::Win32::Foundation::{HWND, LPARAM};
#[cfg(not(test))]
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_DOWN, VK_LBUTTON,
    VK_LEFT, VK_RBUTTON, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};

/// Asks Windows for a `WM_MOUSELEAVE` once the pointer leaves the window (at once, when it
/// is not the window under the pointer).
pub(crate) fn track_leave(hwnd: HWND) -> bool {
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: `track` is a live, complete TRACKMOUSEEVENT for our window.
    unsafe { TrackMouseEvent(&mut track) }.is_ok()
}

pub(crate) fn enabled(controls: &[Control]) -> impl Iterator<Item = &Control> {
    controls
        .iter()
        .filter(|c| c.state != ControlState::Disabled)
}

pub(crate) fn flyout_step(at: Option<usize>, n: usize, forward: bool) -> Option<usize> {
    match (at, forward) {
        _ if n == 0 => None,
        (None, true) => Some(0),
        (None, false) => Some(n - 1),
        (Some(i), true) => Some((i + 1) % n),
        (Some(i), false) => Some((i + n - 1) % n),
    }
}

pub(crate) fn keep_or_first(
    f: &Flyout,
    before: Option<Discriminant<FlyoutKind>>,
    focus: Option<ControlId>,
) -> Option<ControlId> {
    if before == Some(discriminant(&f.kind))
        && focus.is_some_and(|id| enabled(&f.controls).any(|c| c.id == id))
    {
        focus
    } else {
        enabled(&f.controls).next().map(|c| c.id)
    }
}

pub(crate) fn arrow_step(vk: u16, step: i32) -> Option<(i32, i32)> {
    match vk {
        v if v == VK_LEFT.0 => Some((-step, 0)),
        v if v == VK_RIGHT.0 => Some((step, 0)),
        v if v == VK_UP.0 => Some((0, -step)),
        v if v == VK_DOWN.0 => Some((0, step)),
        _ => None,
    }
}

pub(crate) fn is_arrow(vk: u16) -> bool {
    [VK_LEFT.0, VK_UP.0, VK_RIGHT.0, VK_DOWN.0].contains(&vk)
}

/// The mouse messages' flag for the main button held (Windows' `MK_LBUTTON`, in a feature
/// this crate does not otherwise need).
pub(crate) const MK_LBUTTON: usize = 0x0001;

/// The point in a mouse message's `lp`, as signed 16-bit values: client coordinates, or
/// screen ones for `WM_MOUSEWHEEL`.
#[inline]
pub(crate) fn client_point(lp: LPARAM) -> Point {
    Point {
        x: i32::from((lp.0 & 0xffff) as u16 as i16),
        y: i32::from(((lp.0 >> 16) & 0xffff) as u16 as i16),
    }
}

/// Whether the key `vk` is held, as of the message being handled.
#[cfg(not(test))]
#[inline]
pub(crate) fn key_down(vk: u16) -> bool {
    // SAFETY: a plain query.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

/// Under test, whether a test holds the key `vk` ([`hold_keys_for_tests`]), never the
/// real keyboard.
#[cfg(test)]
pub(crate) fn key_down(vk: u16) -> bool {
    HELD_FOR_TESTS.with_borrow(|held| held.contains(&vk))
}

#[cfg(test)]
thread_local! {
    /// The keys [`key_down`] says are held on this thread, under test. Not the thread's key
    /// state: Windows brings that into line with the real keyboard when the user presses or
    /// lets go of a key, even on a thread that reads no input and just set it with
    /// `SetKeyboardState`, so a Shift the user held turned a test's Tab into Shift+Tab.
    static HELD_FOR_TESTS: std::cell::RefCell<Vec<u16>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Holds `keys` down, and only them, as [`key_down`] reads them on this thread.
#[cfg(test)]
pub(crate) fn hold_keys_for_tests(keys: &[u16]) {
    HELD_FOR_TESTS.with_borrow_mut(|held| {
        held.clear();
        held.extend_from_slice(keys);
    });
}

/// Whether Ctrl (either one) is held now, whatever the messages handled so far say: right
/// for a window without the focus too, which gets no key messages.
pub(crate) fn ctrl_held() -> bool {
    // SAFETY: a plain query.
    unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0 }
}

/// Whether the main mouse button is held now, whatever the messages handled so far say.
/// `GetAsyncKeyState` reads the physical buttons, so with the buttons swapped (Windows'
/// left-handed setting) the main one is the right one.
pub(crate) fn main_button_held() -> bool {
    // SAFETY: plain queries.
    unsafe {
        let main = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        GetAsyncKeyState(i32::from(main.0)) < 0
    }
}

/// The answer to a text copy. True only after Windows took it.
pub(crate) type TextAnswer = Box<dyn FnOnce(bool) + Send>;

/// A window's copy function, replaced by a stand-in in tests.
pub(crate) type CopyText = fn(&str, TextAnswer);

/// Queues a copy at the click, logging only the outcome. The window stays
/// responsive even while another application holds the clipboard open.
pub(crate) fn copy_text_then(who: &'static str, text: &str, answer: TextAnswer) {
    snip_output::clipboard::copy_text_then(text, move |result| {
        if let Err(e) = result {
            warn!("{who}: cannot copy the text: {e}");
        }
        answer(result.is_ok());
    });
}

/// The UI feedback for a pending copy. Replacing it, closing the window or
/// leaving the tool discards just that feedback, never the requested copy.
pub(crate) struct PendingText<T> {
    done: Arc<OnceLock<bool>>,
    feedback: T,
}

impl<T> PendingText<T> {
    pub(crate) fn ask(
        copy: impl FnOnce(&str, TextAnswer),
        text: &str,
        feedback: T,
        wake: Option<snip_win::Wake>,
    ) -> Self {
        let done = Arc::new(OnceLock::new());
        let live = Arc::downgrade(&done);
        copy(
            text,
            Box::new(move |copied| {
                if let Some(done) = live.upgrade() {
                    let _ = done.set(copied);
                    if let Some(wake) = wake {
                        wake();
                    }
                }
            }),
        );
        Self { done, feedback }
    }

    /// Once when successful, never on a failure. No waits or locks while pending.
    pub(crate) fn take(pending: &mut Option<Self>) -> Option<T> {
        let copied = *pending.as_ref()?.done.get()?;
        let finished = pending.take()?;
        copied.then_some(finished.feedback)
    }
}

/// Hands `address` to Windows to open, `false` when it could not (logged as `who`'s).
pub(crate) fn open_address_now(who: &str, address: &str) -> bool {
    snip_win::open_address(address)
        .map_err(|e| warn!("{who}: cannot open the QR code's address: {e}"))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn text_copy_confirms_only_the_current_success_after_the_answer() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        let wake: snip_win::Wake = Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let ask = |id| {
            let mut answer = None;
            let pending = PendingText::ask(
                |text, reply| {
                    assert_eq!(text, "a\r\nb");
                    answer = Some(reply);
                },
                "a\r\nb",
                id,
                Some(wake.clone()),
            );
            (Some(pending), answer.unwrap())
        };
        let (mut first, old) = ask(1);
        assert_eq!(PendingText::take(&mut first), None);
        drop(first);
        let (mut second, current) = ask(2);
        old(true);
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert_eq!(PendingText::take(&mut second), None);
        current(true);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(PendingText::take(&mut second), Some(2));
        assert_eq!(PendingText::take(&mut second), None);
        let (mut third, fail) = ask(3);
        fail(false);
        assert_eq!(PendingText::take(&mut third), None);
        assert!(third.is_none());
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
    }
}
