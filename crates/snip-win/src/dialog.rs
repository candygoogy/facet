//! The editor's unsaved-changes question ("Do you want to save your
//! work?" / "There are unsaved changes." with Save, Don't save and Cancel): its words, and
//! the system dialog that asks it when the editor cannot paint its own (its swap chain is
//! lost).
//!
//! A task dialog owned by the editor. `TaskDialogIndirect` lives only in comctl32's version
//! 6, which a program gets through its manifest (`facet.exe` embeds one); linked directly,
//! a program without that manifest would not even start. So it is looked up when the
//! question is asked, and where it is missing a message box with Yes, No and Cancel asks
//! the same question.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDF_ALLOW_DIALOG_CANCELLATION,
    TDF_POSITION_RELATIVE_TO_WINDOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDNO, IDYES, MB_DEFBUTTON1, MB_YESNOCANCEL, MESSAGEBOX_RESULT, MessageBoxW,
};
use windows::core::{BOOL, HRESULT, HSTRING, PCWSTR, s, w};

/// What the user chose when closing a picture with unsaved changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseChoice {
    /// Save, then close.
    Save,
    /// Close without saving ("Don't save").
    Discard,
    /// Keep the window open.
    Cancel,
}

/// The strings, as Snipping Tool has them (`UnsavedContentConfirmationDialog*`).
pub const UNSAVED_TITLE: &str = "Do you want to save your work?";
/// The dialog's second line.
pub const UNSAVED_TEXT: &str = "There are unsaved changes.";
/// The buttons' labels.
pub const SAVE_LABEL: &str = "Save";
/// Closes without saving.
pub const DISCARD_LABEL: &str = "Don\u{2019}t save";
/// Keeps the window open.
pub const CANCEL_LABEL: &str = "Cancel";

/// The task dialog's button ids.
const SAVE_ID: i32 = 100;
const DISCARD_ID: i32 = 101;
const CANCEL_ID: i32 = 102;

/// What the task dialog's answer `button` means. Esc and the dialog's close button give
/// `IDCANCEL`, which keeps the window open, as Cancel does.
pub(crate) fn choice_of(button: i32) -> CloseChoice {
    match button {
        SAVE_ID => CloseChoice::Save,
        DISCARD_ID => CloseChoice::Discard,
        _ => CloseChoice::Cancel,
    }
}

/// What the message box's answer means (the fallback without comctl32 6).
fn choice_of_box(answer: MESSAGEBOX_RESULT) -> CloseChoice {
    if answer == IDYES {
        CloseChoice::Save
    } else if answer == IDNO {
        CloseChoice::Discard
    } else {
        CloseChoice::Cancel
    }
}

type TaskDialogIndirectFn =
    unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut BOOL) -> HRESULT;

/// `TaskDialogIndirect` from comctl32 6, if this program has it.
fn task_dialog() -> Option<TaskDialogIndirectFn> {
    // SAFETY: loading a system library by name; its handle is kept for the process's life
    // (never freed), so the function pointer below stays valid.
    let module = unsafe { LoadLibraryW(w!("comctl32.dll")) }.ok()?;
    // SAFETY: a live module handle and a NUL-terminated name.
    let f = unsafe { GetProcAddress(module, s!("TaskDialogIndirect")) }?;
    // SAFETY: comctl32 exports TaskDialogIndirect with exactly this signature (commctrl.h:
    // `HRESULT TaskDialogIndirect(const TASKDIALOGCONFIG*, int*, int*, BOOL*)`, stdcall,
    // which is "system").
    Some(unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogIndirectFn>(f)
    })
}

/// Asks whether to save the changes of the window `owner` before it closes: a modal
/// dialog over it ("Do you want to save your work?" / "There are unsaved changes."), Save
/// first and focused (TODO: observe which button Snipping Tool focuses). Blocks until
/// answered; anything but Save or Don't save is Cancel.
pub fn ask_unsaved(owner: isize) -> CloseChoice {
    let parent = HWND(owner as *mut core::ffi::c_void);
    let Some(dialog) = task_dialog() else {
        let text = HSTRING::from(format!("{UNSAVED_TITLE}\n\n{UNSAVED_TEXT}"));
        // SAFETY: both strings live through the call; a stale owner only fails the call.
        let answer = unsafe {
            MessageBoxW(
                Some(parent),
                &text,
                w!("Facet"),
                MB_YESNOCANCEL | MB_DEFBUTTON1,
            )
        };
        return choice_of_box(answer);
    };
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
    let (title, text, app) = (wide(UNSAVED_TITLE), wide(UNSAVED_TEXT), wide("Facet"));
    let labels = [
        (SAVE_ID, wide(SAVE_LABEL)),
        (DISCARD_ID, wide(DISCARD_LABEL)),
        (CANCEL_ID, wide(CANCEL_LABEL)),
    ];
    let buttons: Vec<TASKDIALOG_BUTTON> = labels
        .iter()
        .map(|(id, label)| TASKDIALOG_BUTTON {
            nButtonID: *id,
            pszButtonText: PCWSTR(label.as_ptr()),
        })
        .collect();
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: parent,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        pszWindowTitle: PCWSTR(app.as_ptr()),
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: SAVE_ID,
        ..Default::default()
    };
    let mut button = 0i32;
    // SAFETY: `config` and everything it points to (strings, buttons) live through the
    // call, which returns only when the dialog has closed; the out-pointers are a live
    // local or null, which the function allows.
    let shown = unsafe {
        dialog(
            &config,
            &mut button,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if shown.is_err() {
        return CloseChoice::Cancel;
    }
    choice_of(button)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::IDCANCEL;

    #[test]
    fn the_buttons_mean_save_discard_and_cancel() {
        assert_eq!(choice_of(SAVE_ID), CloseChoice::Save);
        assert_eq!(choice_of(DISCARD_ID), CloseChoice::Discard);
        assert_eq!(choice_of(CANCEL_ID), CloseChoice::Cancel);
        // Esc and the dialog's own close button keep the window open.
        assert_eq!(choice_of(IDCANCEL.0), CloseChoice::Cancel);
        assert_eq!(choice_of(0), CloseChoice::Cancel);
    }

    #[test]
    fn the_message_box_fallback_means_the_same() {
        assert_eq!(choice_of_box(IDYES), CloseChoice::Save);
        assert_eq!(choice_of_box(IDNO), CloseChoice::Discard);
        assert_eq!(choice_of_box(IDCANCEL), CloseChoice::Cancel);
    }
}
