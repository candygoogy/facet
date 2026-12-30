//! Non-terminal actions on the no-activate preview. Keep the same HWND
//! throughout the picker and let the next capture replace the card as usual.
use super::*;
use snip_win::share::Job;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetForegroundWindow, MF_STRING, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_CONTEXTMENU, WM_KEYDOWN,
};

pub(super) fn anchor(layout: &PreviewLayout) -> Option<Point> {
    let share = layout
        .buttons
        .iter()
        .find(|b| b.action == PreviewAction::Share)?;
    Some(Point {
        x: share.rect.left,
        y: share.rect.bottom,
    })
}

pub(super) fn pause(shared: &Shared) -> Option<(HWND, Point)> {
    let hwnd = shared.hwnd.get()?;
    if shared.done.get() {
        return None;
    }
    let mut inner = shared.inner.try_borrow_mut().ok()?;
    // Until the last frame of the blend the action would refer to the
    // incoming capture while the old one is still visible.
    if inner.replacing.is_some()
        || inner.broken
        || (shared.stay_timer.suspended.get() && shared.share.borrow().is_none())
    {
        return None;
    }
    let button = anchor(&inner.layout)?;
    shared.stay_timer.suspended.set(true);
    shared.stay_timer.cancel(hwnd);
    hide_tip(&mut inner, hwnd, &shared.tip_timer);
    inner.pressed = None;
    inner.stale = true;
    sync_looks(&mut inner);
    Some((
        hwnd,
        Point {
            x: inner.origin.x + button.x,
            y: inner.placed.y + button.y,
        },
    ))
}

fn resume(shared: &Shared) {
    shared.stay_timer.suspended.set(false);
    if !shared.done.get()
        && let Some(hwnd) = shared.hwnd.get()
        && let Ok(inner) = shared.inner.try_borrow()
        && inner.phase == Phase::Shown
    {
        start_stay(&inner, hwnd, &shared.stay_timer);
    }
}

pub(super) fn request(shared: &Shared) {
    if pause(shared).is_some() {
        choose(shared);
    }
}

fn choose(shared: &Shared) {
    if !shared.done.get() && shared.share.borrow().as_ref().is_none_or(Job::can_restart) {
        shared.share.take();
        (shared.on_action)(PreviewAction::Share);
    }
}

impl Preview {
    pub(crate) fn share_area(&self) -> Rect {
        let inner = self.shared.inner.borrow();
        inner.layout.card.translate(inner.origin.x, inner.origin.y)
    }

    pub(crate) fn set_share(&self, job: Option<Job>) {
        if self.shared.done.get() || self.shared.hwnd.get().is_none() {
            return;
        }
        let reset = job.is_none();
        self.shared.share.replace(job);
        if reset {
            resume(&self.shared);
        }
    }

    pub(crate) fn poll_share(&self) -> Result<(), WinError> {
        let Some(mut job) = self.shared.share.take() else {
            return Ok(());
        };
        let Some(hwnd) = self.shared.hwnd.get() else {
            return Ok(());
        };
        // Sharing can pump window messages. Never borrow the card through it.
        let result = job.poll(hwnd.0 as isize);
        if !self.shared.done.get() && self.shared.share.borrow().is_none() {
            self.set_share((result.is_ok() && !job.finished()).then_some(job));
        }
        result.map(|_| ())
    }
}

// Use a real Windows menu here. Unlike the no-activate card it supports
// keyboard navigation and Narrator without installing a global shortcut.
fn popup(hwnd: HWND, at: Point) -> windows::core::Result<bool> {
    // SAFETY: this menu and the live preview belong to the calling thread.
    // Append copies the label. No borrowed card state crosses the menu loop.
    unsafe {
        let menu = CreatePopupMenu()?;
        let previous = GetForegroundWindow();
        let choice = AppendMenuW(menu, MF_STRING, 1, w!("&Share")).map(|()| {
            let _ = snip_win::try_foreground(hwnd.0 as isize);
            TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                None,
                hwnd,
                None,
            )
            .0 == 1
        });
        let _ = DestroyMenu(menu);
        if !previous.is_invalid() && previous != hwnd && GetForegroundWindow() == hwnd {
            let _ = snip_win::try_foreground(previous.0 as isize);
        }
        choice
    }
}

pub(super) fn handle(shared: &Shared, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SPACE};
    match msg {
        WM_CONTEXTMENU => {
            let Some((_, button)) = pause(shared) else {
                return false;
            };
            let at = if lp.0 == -1 { button } else { client_point(lp) };
            if popup(hwnd, at).unwrap_or(false) {
                choose(shared);
            } else if shared.share.borrow().is_none() {
                resume(shared);
            }
            true
        }
        WM_KEYDOWN if [VK_RETURN.0, VK_SPACE.0].contains(&(wp.0 as u16)) => {
            if lp.0 & (1 << 30) == 0
                && shared
                    .inner
                    .try_borrow()
                    .is_ok_and(|s| s.hover == Some(PreviewAction::Share))
            {
                request(shared);
                return true;
            }
            false
        }
        _ => false,
    }
}
