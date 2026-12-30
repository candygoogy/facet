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

use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDF_ALLOW_DIALOG_CANCELLATION,
    TDF_POSITION_RELATIVE_TO_WINDOW,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FileOpenDialog, IFileOpenDialog,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDNO, IDYES, MB_DEFBUTTON1, MB_DEFBUTTON2, MB_ICONERROR, MB_OK, MB_YESNO, MB_YESNOCANCEL,
    MESSAGEBOX_RESULT, MessageBoxW,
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
    question(owner, UNSAVED_TITLE, UNSAVED_TEXT, None)
}

/// Reports an error even if the application has no working renderer.
pub fn show_error(text: &str) {
    // SAFETY: both strings live through the call; no owner window.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("Facet"),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// What would cause the remaining unsaved pictures to be lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LossAction {
    /// Quit from Facet or the command line.
    Quit,
    /// Install an update.
    Install,
    /// End the Windows session after a save failed.
    SignOut,
    /// End the Windows session before a save has answered.
    StillSaving,
}

/// Confirm losing all remaining failed pictures. Cancel is the default.
pub fn confirm_loss(count: usize, action: LossAction) -> bool {
    let (title, text, action) = loss_text(count, action);
    question(0, &title, &text, Some(action)) == CloseChoice::Discard
}

fn loss_text(count: usize, action: LossAction) -> (String, String, &'static str) {
    let (verb, action) = match action {
        LossAction::Install => ("install", "Install anyway"),
        LossAction::Quit => ("quit", "Quit anyway"),
        LossAction::SignOut => ("sign out", "Sign out anyway"),
        LossAction::StillSaving => {
            return (
                "Facet is still saving screenshots.".into(),
                "If you sign out now, you may lose pictures and edits.".into(),
                "Sign out anyway",
            );
        }
    };
    let (subject, result) = if count == 1 {
        ("A screenshot".into(), "it’s lost.")
    } else {
        (format!("{count} screenshots"), "they’re lost.")
    };
    (
        format!("{subject} couldn’t be saved."),
        format!("If you {verb} now, {result}"),
        action,
    )
}

fn question(owner: isize, title: &str, reason: &str, discard: Option<&str>) -> CloseChoice {
    let parent = HWND(owner as *mut core::ffi::c_void);
    let Some(dialog) = task_dialog() else {
        let (text, buttons) = match discard {
            Some(action) => (
                format!("{title}\n\n{reason} {action}?"),
                MB_YESNO | MB_DEFBUTTON2,
            ),
            None => (
                format!("{title}\n\n{reason}"),
                MB_YESNOCANCEL | MB_DEFBUTTON1,
            ),
        };
        // SAFETY: the text lives through the call and a stale owner only fails it.
        let answer =
            unsafe { MessageBoxW(Some(parent), &HSTRING::from(text), w!("Facet"), buttons) };
        return match discard {
            Some(_) if answer == IDYES => CloseChoice::Discard,
            Some(_) => CloseChoice::Cancel,
            None => choice_of_box(answer),
        };
    };
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
    let (title, text, app) = (wide(title), wide(reason), wide("Facet"));
    let labels = [
        (SAVE_ID, wide(SAVE_LABEL)),
        (DISCARD_ID, wide(discard.unwrap_or(DISCARD_LABEL))),
        (CANCEL_ID, wide(CANCEL_LABEL)),
    ];
    let buttons: Vec<TASKDIALOG_BUTTON> = labels[usize::from(discard.is_some())..]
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
        nDefaultButton: if discard.is_some() {
            CANCEL_ID
        } else {
            SAVE_ID
        },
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

/// Shows Windows' own Open dialog over `owner` (0 for none), filtered to PNG, JPG, BMP and
/// WebP pictures. Blocks until the user chooses a file or cancels.
///
/// Safe to call from any thread (including MTA thread pools): if the calling thread is
/// already in an MTA COM apartment, the dialog runs on a short-lived STA thread.
pub fn open_picture_dialog(owner: isize) -> Option<PathBuf> {
    // SAFETY: plain COM init on the calling thread; uninitialised on drop when owned.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if hr == RPC_E_CHANGED_MODE {
        return std::thread::Builder::new()
            .name("facet-open-dialog".into())
            .spawn(move || open_picture_dialog_sta(owner))
            .ok()
            .and_then(|t| t.join().ok())
            .flatten();
    }
    if hr.is_err() {
        tracing::warn!(code = hr.0, "open dialog: COM init failed");
        return None;
    }
    struct Sta;
    impl Drop for Sta {
        fn drop(&mut self) {
            // SAFETY: matches the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
    let _sta = Sta;
    run_open_picture_dialog(owner)
}

fn open_picture_dialog_sta(owner: isize) -> Option<PathBuf> {
    // SAFETY: fresh thread has no COM apartment yet.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if let Err(e) = init.ok() {
        tracing::warn!(code = e.code().0, "open dialog: STA COM init failed");
        return None;
    }
    struct Sta;
    impl Drop for Sta {
        fn drop(&mut self) {
            // SAFETY: matches the successful `CoInitializeEx` above.
            unsafe { CoUninitialize() };
        }
    }
    let _sta = Sta;
    run_open_picture_dialog(owner)
}

fn run_open_picture_dialog(owner: isize) -> Option<PathBuf> {
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let title = wide("Open a picture");
    let label = wide("Pictures (PNG, JPG, BMP, WebP)");
    let spec = wide(&crate::open_with::picture_filter());
    let types = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(label.as_ptr()),
        pszSpec: PCWSTR(spec.as_ptr()),
    }];
    let parent = (owner != 0).then_some(HWND(owner as *mut core::ffi::c_void));
    // SAFETY: COM is initialised as STA on this thread; every string is NUL-terminated and
    // outlives the dialog; a stale `owner` only makes `Show` fail.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .inspect_err(|e| tracing::warn!(code = e.code().0, "open dialog: create failed"))
            .ok()?;
        dialog.SetTitle(PCWSTR(title.as_ptr())).ok()?;
        dialog.SetFileTypes(&types).ok()?;
        dialog.SetFileTypeIndex(1).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM)
            .ok()?;
        if let Err(e) = dialog.Show(parent) {
            if e.code() != ERROR_CANCELLED.to_hresult() {
                tracing::warn!(code = e.code().0, "open dialog: show failed");
            }
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast_const().cast()));
        path.ok().map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::IDCANCEL;

    #[test]
    fn sign_out_names_the_loss_only_if_the_session_ends() {
        for (count, result) in [(1, "it’s lost."), (3, "they’re lost.")] {
            let (_, text, label) = loss_text(count, LossAction::SignOut);
            assert_eq!(text, format!("If you sign out now, {result}"));
            assert_eq!(label, "Sign out anyway");
        }
        let (title, text, label) = loss_text(0, LossAction::StillSaving);
        assert_eq!(title, "Facet is still saving screenshots.");
        assert!(text.contains("sign out") && text.contains("may lose"));
        assert_eq!(label, "Sign out anyway");
    }

    #[test]
    fn loss_question_counts_the_pictures_and_names_the_action() {
        for (which, verb, action) in [
            (LossAction::Quit, "quit", "Quit anyway"),
            (LossAction::Install, "install", "Install anyway"),
        ] {
            let (title, text, label) = loss_text(1, which);
            assert_eq!(title, "A screenshot couldn’t be saved.");
            assert_eq!(text, format!("If you {verb} now, it’s lost."));
            assert_eq!(label, action);
            let (title, text, label) = loss_text(3, which);
            assert_eq!(title, "3 screenshots couldn’t be saved.");
            assert_eq!(text, format!("If you {verb} now, they’re lost."));
            assert_eq!(label, action);
        }
    }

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
