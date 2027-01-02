use windows::Win32::UI::WindowsAndMessaging::{
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_QS_SENDMESSAGE, PeekMessageW,
    QS_SENDMESSAGE,
};

use super::{ClipError, RETRY_GAPS, WinError};

fn open_failure(code: windows::core::HRESULT) -> ClipError {
    use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_BUSY};
    if code == E_ACCESSDENIED || code == ERROR_BUSY.to_hresult() {
        ClipError::Busy
    } else {
        ClipError::Win(WinError::new("OpenClipboard", code.0))
    }
}

pub(super) fn open(
    owner: bool,
    mut attempt: impl FnMut() -> windows::core::Result<()>,
) -> Result<u32, ClipError> {
    let mut retries = 0;
    loop {
        let Err(error) = attempt() else {
            return Ok(retries);
        };
        let Some(gap) = RETRY_GAPS.get(retries as usize) else {
            return Err(open_failure(error.code()));
        };
        if owner {
            // The reader can be holding the clipboard until we answer WM_RENDERFORMAT.
            // Leave posted copies and WM_CLOSE for the outer loop.
            let ms = gap.as_millis().max(1) as u32;
            // SAFETY: this thread's queue, no handles, a live output buffer.
            unsafe {
                let _ = MsgWaitForMultipleObjectsEx(None, ms, QS_SENDMESSAGE, MWMO_INPUTAVAILABLE);
                let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_QS_SENDMESSAGE);
            }
        } else {
            std::thread::sleep(*gap);
        }
        retries += 1;
    }
}
