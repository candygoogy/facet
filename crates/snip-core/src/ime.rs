//! A window borrows the thread's default input context. Never close that shared
//! context or change its conversion mode. Detach it from shortcut surfaces only.
use crate::markup::Markup;
use snip_draw::Effect;
use snip_geometry::PointF;
use snip_render::ViewTransform;
use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::SystemServices::{LANG_CHINESE, LANG_JAPANESE, LANG_KOREAN};
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyboardLayout, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// One keyboard focus per UI thread. Keep this outside GWLP_USERDATA: focus and
// destruction messages also arrive with the state borrowed or already cleared.
#[derive(Clone, Copy)]
struct Focus {
    hwnd: HWND,
    detached: Option<HIMC>,
}

thread_local! {
    static FOCUS: Cell<Option<Focus>> = const { Cell::new(None) };
}

fn cjk(layout: usize) -> bool {
    // PRIMARYLANGID of the HKL's low word.
    matches!(
        layout as u32 & 0x3ff,
        LANG_CHINESE | LANG_JAPANESE | LANG_KOREAN
    )
}

fn associate(hwnd: HWND, context: HIMC) -> HIMC {
    // SAFETY: this thread's window and either null or its own previous association.
    unsafe { ImmAssociateContext(hwnd, context) }
}

fn switch(hwnd: HWND, typing: bool, swap: impl Fn(HWND, HIMC) -> HIMC) {
    let Some(mut f) = FOCUS.get().filter(|f| f.hwnd == hwnd) else {
        return;
    };
    match (typing, f.detached) {
        (true, Some(old)) => {
            f.detached = None;
            FOCUS.set(Some(f));
            if !old.is_invalid() {
                swap(hwnd, old);
            }
        }
        (false, None) => {
            // IMM can call the window procedure synchronously. Mark the transition
            // before entering it, and undo it if the window lost focus meanwhile.
            f.detached = Some(HIMC::default());
            FOCUS.set(Some(f));
            let old = swap(hwnd, HIMC::default());
            if FOCUS
                .get()
                .is_some_and(|now| now.hwnd == hwnd && now.detached.is_some())
            {
                f.detached = Some(old);
                FOCUS.set(Some(f));
            } else if !old.is_invalid() {
                swap(hwnd, old);
            }
        }
        _ => {}
    }
}

fn release(hwnd: HWND, swap: impl Fn(HWND, HIMC) -> HIMC) {
    if let Some(f) = FOCUS.get().filter(|f| f.hwnd == hwnd) {
        FOCUS.set(None);
        restore_position(hwnd);
        if let Some(old) = f.detached.filter(|h| !h.is_invalid()) {
            swap(hwnd, old);
        }
    }
}

pub(crate) fn leave(hwnd: HWND) {
    release(hwnd, associate);
}

fn enter(hwnd: HWND, layout: usize, swap: impl Fn(HWND, HIMC) -> HIMC) {
    if let Some(f) = FOCUS.get() {
        release(f.hwnd, &swap);
    }
    if cjk(layout) {
        FOCUS.set(Some(Focus {
            hwnd,
            detached: None,
        }));
        switch(hwnd, false, swap);
    }
}

/// Run before borrowing the window state. Leave candidate UI to Windows, but
/// draw the composition ourselves, in the caption's own font and transform.
pub(crate) fn focus(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LPARAM> {
    // Ask before borrowing the state: an IME can synchronously send the final
    // result and END in response. If it sends neither, keep the visible draft.
    let key = msg == WM_KEYDOWN && (wp.0 == VK_ESCAPE.0 as usize || wp.0 == VK_RETURN.0 as usize);
    if (key || handoff(msg, wp))
        && positioned(hwnd)
        && !COMPLETING.get()
        && let Some(context) = Context::get(hwnd)
    {
        let cancel = key && wp.0 == VK_ESCAPE.0 as usize;
        COMPLETING.set(!cancel);
        let action = if cancel { CPS_CANCEL } else { CPS_COMPLETE };
        // SAFETY: the focused window's borrowed input context.
        unsafe {
            let _ = ImmNotifyIME(context.1, NI_COMPOSITIONSTR, action, 0);
        }
        COMPLETING.set(false);
        // A synchronous result has already handled this key. Otherwise
        // label_key will finish just the preedit, leaving the label open.
        if key && !positioned(hwnd) {
            return None;
        }
    }
    match msg {
        WM_SETFOCUS => {
            // SAFETY: query this thread only.
            enter(hwnd, unsafe { GetKeyboardLayout(0) }.0 as usize, associate);
        }
        // SAFETY: GetFocus is a query on this thread's input queue.
        WM_INPUTLANGCHANGE if unsafe { GetFocus() } == hwnd => {
            enter(hwnd, lp.0 as usize, associate)
        }
        WM_KILLFOCUS | WM_DESTROY | WM_NCDESTROY => leave(hwnd),
        WM_SHOWWINDOW if wp.0 == 0 => leave(hwnd),
        WM_IME_SETCONTEXT if wp.0 != 0 && active(hwnd) => {
            return Some(LPARAM(lp.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize)));
        }
        _ => {}
    }
    Some(lp)
}

fn active(hwnd: HWND) -> bool {
    FOCUS.get().is_some_and(|f| f.hwnd == hwnd)
}

#[cfg(test)]
pub(crate) fn simulate_focus(hwnd: HWND, typing: bool) -> bool {
    // Test windows never acquire real focus or call IMM.
    let associated = Cell::new(HIMC(std::ptr::dangling_mut()));
    let swap = |_, next| associated.replace(next);
    enter(hwnd, 0x0804, swap);
    switch(hwnd, typing, swap);
    let enabled = !associated.get().is_invalid();
    if !typing {
        release(hwnd, swap);
    }
    enabled
}

struct Context(HWND, HIMC);

impl Context {
    fn get(hwnd: HWND) -> Option<Self> {
        // SAFETY: this window is handling its own IME message on the UI thread.
        let h = unsafe { ImmGetContext(hwnd) };
        if h.is_invalid() {
            None
        } else {
            Some(Self(hwnd, h))
        }
    }

    fn text(&self, kind: IME_COMPOSITION_STRING) -> Option<String> {
        // SAFETY: IMM reports bytes, excluding any terminator. Check both lengths
        // before reading the UTF-16 buffer, including the no-data error codes.
        unsafe {
            let bytes = u32::try_from(ImmGetCompositionStringW(self.1, kind, None, 0)).ok()?;
            if bytes % 2 != 0 {
                return None;
            }
            if bytes == 0 {
                return Some(String::new());
            }
            let mut buf = vec![0u16; bytes as usize / 2];
            let n = ImmGetCompositionStringW(self.1, kind, Some(buf.as_mut_ptr().cast()), bytes);
            (n == bytes as i32).then(|| String::from_utf16_lossy(&buf))
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: paired with the successful ImmGetContext on this thread.
        unsafe {
            let _ = ImmReleaseContext(self.0, self.1);
        }
    }
}

thread_local! {
    static POSITION: Cell<Option<(HWND, CANDIDATEFORM)>> = const { Cell::new(None) };
    static COMPLETING: Cell<bool> = const { Cell::new(false) };
}

fn positioned(hwnd: HWND) -> bool {
    POSITION.get().is_some_and(|(owner, _)| owner == hwnd)
}

fn restore_position(hwnd: HWND) {
    if let Some((_, form)) = POSITION.get().filter(|(owner, _)| *owner == hwnd) {
        POSITION.set(None);
        if let Some(context) = Context::get(hwnd) {
            // SAFETY: the saved form belongs to this window's still-associated context.
            unsafe {
                let _ = ImmSetCandidateWindow(context.1, &form);
            }
        }
    }
}

fn candidate(view: ViewTransform, caret: (PointF, PointF)) -> CANDIDATEFORM {
    let point = |p| {
        let p = view.point(p);
        POINT {
            x: p.x.round() as i32,
            y: p.y.round() as i32,
        }
    };
    let (a, b) = (point(caret.0), point(caret.1));
    CANDIDATEFORM {
        dwIndex: 0,
        dwStyle: CFS_EXCLUDE,
        ptCurrentPos: a,
        rcArea: RECT {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            right: a.x.max(b.x).saturating_add(1),
            bottom: a.y.max(b.y).saturating_add(1),
        },
    }
}

fn position(hwnd: HWND, markup: &Markup, view: ViewTransform) {
    let Some(caret) = markup.ime_caret() else {
        return;
    };
    let Some(context) = Context::get(hwnd) else {
        return;
    };
    // SAFETY: local forms, valid for the duration of these synchronous calls.
    unsafe {
        if POSITION.get().is_none() {
            let mut old = CANDIDATEFORM::default();
            if !ImmGetCandidateWindow(context.1, 0, &mut old).as_bool() {
                old = CANDIDATEFORM::default();
            }
            POSITION.set(Some((hwnd, old)));
        }
        let _ = ImmSetCandidateWindow(context.1, &candidate(view, caret));
    }
}

fn handoff(msg: u32, wp: WPARAM) -> bool {
    matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_RBUTTONDOWN
            | WM_NCLBUTTONDOWN
            | WM_CONTEXTMENU
            | WM_KILLFOCUS
            | WM_CLOSE
            | WM_DISPLAYCHANGE
            | WM_INPUTLANGCHANGE
            | crate::uia::WM_UIA_ACT
    ) || msg == WM_ACTIVATE && wp.0 as u16 == WA_INACTIVE as u16
        || matches!(msg, WM_IME_SETCONTEXT | WM_SHOWWINDOW) && wp.0 == 0
}

/// Handle the composition ourselves. Passing a handled result to DefWindowProc
/// as well would insert it a second time via WM_IME_CHAR and WM_CHAR.
pub(crate) fn message(
    hwnd: HWND,
    markup: &mut Markup,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> Option<Effect> {
    if handoff(msg, wp) {
        markup.keep_composition();
        return None;
    }
    if !matches!(
        msg,
        WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION
    ) || !active(hwnd)
        || !markup.ime_typing()
    {
        return None;
    }
    match msg {
        WM_IME_STARTCOMPOSITION => {
            markup.start_composition();
            Some(Effect::None)
        }
        WM_IME_ENDCOMPOSITION if COMPLETING.get() => {
            markup.keep_composition();
            Some(Effect::None)
        }
        WM_IME_ENDCOMPOSITION => Some(markup.compose("", "", 0)),
        _ => {
            let flags = lp.0 as u32;
            if flags == 0 {
                if COMPLETING.get() {
                    markup.keep_composition();
                }
                return Some(markup.compose("", "", 0));
            }
            let context = Context::get(hwnd)?;
            let result = if flags & GCS_RESULTSTR.0 != 0 {
                let Some(result) = context.text(GCS_RESULTSTR) else {
                    // Fall back to the default WM_IME_CHAR path with the
                    // original selection, free of any temporary text.
                    markup.compose("", "", 0);
                    return None;
                };
                result
            } else {
                String::new()
            };
            let preedit = if flags & (GCS_COMPSTR.0 | GCS_CURSORPOS.0) != 0 {
                match context.text(GCS_COMPSTR) {
                    Some(text) => text,
                    None if result.is_empty() => return Some(Effect::None),
                    None => String::new(),
                }
            } else if flags & GCS_RESULTSTR.0 == 0 {
                return Some(Effect::None);
            } else {
                String::new()
            };
            if preedit.is_empty() && COMPLETING.get() && result.is_empty() {
                markup.keep_composition();
                return Some(Effect::None);
            }
            // SAFETY: GCS_CURSORPOS returns the index directly, without a buffer.
            let cursor = unsafe { ImmGetCompositionStringW(context.1, GCS_CURSORPOS, None, 0) };
            Some(markup.compose(
                &result,
                &preedit,
                usize::try_from(cursor).unwrap_or(usize::MAX),
            ))
        }
    }
}

/// Called once the message has taken effect. No Windows calls for ordinary
/// keys, pointer motion or a non-CJK layout.
pub(crate) fn sync(
    hwnd: HWND,
    markup: &Markup,
    msg: u32,
    wp: WPARAM,
    view: impl FnOnce() -> ViewTransform,
) {
    if !active(hwnd) {
        return;
    }
    if !markup.composing() {
        restore_position(hwnd);
    }
    switch(hwnd, markup.ime_typing(), associate);
    if markup.composing()
        && (matches!(
            msg,
            WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_SIZE | WM_DPICHANGED | WM_MOUSEWHEEL
        ) || msg == WM_IME_NOTIFY && wp.0 == IMN_OPENCANDIDATE as usize)
    {
        position(hwnd, markup, view());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_keeps_the_exact_association_through_focus_tool_and_layout_changes() {
        let windows = [HWND(std::ptr::dangling_mut()), HWND(2usize as _)];
        let contexts = [Cell::new(HIMC(17usize as _)), Cell::new(HIMC(42usize as _))];
        let swaps = Cell::new(0);
        let swap = |hwnd, h| {
            swaps.set(swaps.get() + 1);
            contexts[usize::from(hwnd == windows[1])].replace(h)
        };
        let [a, b] = windows;
        enter(a, 0x0409, swap);
        for typing in [true, false].into_iter().cycle().take(1000) {
            switch(a, typing, swap);
        }
        assert_eq!(swaps.get(), 0);
        for locale in [0x0404, 0x0804, 0x0411, 0x0412] {
            enter(a, locale, swap);
            assert!(contexts[0].get().is_invalid());
            let count = swaps.get();
            for _ in 0..1000 {
                switch(a, false, swap);
            }
            assert_eq!(swaps.get(), count);
            switch(a, true, swap);
            assert_eq!(contexts[0].get(), HIMC(17usize as _));
            switch(a, false, swap);
            enter(b, locale, swap);
            // A late KILLFOCUS or destruction must not touch the new owner.
            release(a, swap);
            assert_eq!(contexts[0].get(), HIMC(17usize as _));
            assert!(contexts[1].get().is_invalid());
            enter(b, 0x0409, swap);
            release(b, swap);
            assert_eq!(contexts[1].get(), HIMC(42usize as _));
        }
    }

    #[test]
    fn ime_loss_during_detach_restores_once_even_without_window_state() {
        let hwnd = HWND(3usize as _);
        for msg in [WM_KILLFOCUS, WM_SHOWWINDOW, WM_DESTROY, WM_NCDESTROY] {
            let original = HIMC(31usize as _);
            let context = Cell::new(original);
            let calls = Cell::new(0);
            enter(hwnd, 0x0411, |_, h| {
                calls.set(calls.get() + 1);
                let old = context.replace(h);
                if h.is_invalid() {
                    let _ = focus(hwnd, msg, WPARAM(0), LPARAM(0));
                }
                old
            });
            assert_eq!(calls.get(), 2);
            assert_eq!(context.get(), original);
            assert!(!active(hwnd));
        }
    }

    #[test]
    fn ime_candidate_excludes_the_caret_in_physical_client_pixels() {
        let start = PointF { x: 32., y: 80. };
        let end = PointF { x: 32., y: 100. };
        for scale in [1., 1.5, 2.] {
            let view = ViewTransform {
                scale,
                offset: PointF { x: -12., y: 6. },
            };
            let form = candidate(view, (start, end));
            assert_eq!(form.ptCurrentPos.x, (32. * scale) as i32 - 12);
            assert_eq!(form.ptCurrentPos.y, (80. * scale) as i32 + 6);
            assert_eq!(form.rcArea.bottom, (100. * scale) as i32 + 7);
        }
        let view = ViewTransform {
            scale: 1.,
            offset: PointF { x: 1920., y: 400. },
        };
        let form = candidate(
            view,
            (PointF { x: -100., y: -300. }, PointF { x: -80., y: -300. }),
        );
        assert_eq!((form.ptCurrentPos.x, form.ptCurrentPos.y), (1820, 100));
        assert!(form.rcArea.bottom > form.rcArea.top && form.rcArea.right > form.rcArea.left);
    }
}
