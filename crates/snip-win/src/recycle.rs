//! Moving a file to the Recycle Bin, as Delete in File Explorer does, never deleting it for
//! good: where the Recycle Bin cannot take the file (a drive without one, a file too big for
//! it), nothing is deleted and the move fails with [`RecycleError::NoRecycleBin`], so the
//! caller can ask before deleting it for good, as File Explorer does.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

use windows::Win32::Foundation::E_ABORT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NO_UI, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, implement};

use crate::WinError;

/// Why a file was not moved to the Recycle Bin. Either way the file is still where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecycleError {
    /// The Recycle Bin cannot take the file: it is turned off for the file's drive, the
    /// drive has none, or the file is too big for it. Only deleting it for good would remove
    /// it.
    #[error("the Recycle Bin cannot take the file")]
    NoRecycleBin,
    /// Any other failure, such as a file in use.
    #[error(transparent)]
    Failed(#[from] WinError),
}

/// Moves the file at `path` (a full path) to the Recycle Bin, with no window of any kind:
/// no progress, no question, no error message. The shell's file operation runs on the
/// calling thread and takes as long as the move does: call it from a worker, never from a
/// window's thread.
///
/// Fails, leaving the file where it is: with [`RecycleError::NoRecycleBin`] when the shell
/// would delete it for good instead of recycling it, and with [`RecycleError::Failed`] when
/// the file is in use or the move fails for any other reason.
pub fn recycle_file(path: &Path) -> Result<(), RecycleError> {
    // SAFETY: plain call; balanced by CoUninitialize below when it succeeded. The shell's
    // file operation works only in a single-threaded apartment.
    let com =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    let r = recycle_in_apartment(path);
    if com {
        // SAFETY: matches the successful CoInitializeEx above, on this thread.
        unsafe { CoUninitialize() };
    }
    r
}

fn recycle_in_apartment(path: &Path) -> Result<(), RecycleError> {
    let name = HSTRING::from(path.as_os_str());
    // SAFETY: `name` is a live wide string for the call; no bind context.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&name, None) }
        .map_err(|e| WinError::from_win("recycle: SHCreateItemFromParsingName", &e))?;
    // SAFETY: plain creation of the shell's file operation object.
    let op: IFileOperation =
        unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| WinError::from_win("recycle: CoCreateInstance(FileOperation)", &e))?;
    let outcome = Arc::new(Outcome::default());
    let sink: IFileOperationProgressSink = RecycleOnly {
        outcome: Arc::clone(&outcome),
    }
    .into();
    // SAFETY: calls on live COM objects made above; the item and the sink are kept alive by
    // the operation for as long as it needs them.
    unsafe {
        // No UI at all; recycle rather than delete; stop at the first error rather than
        // skip it, so a failure is reported.
        op.SetOperationFlags(FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)
            .map_err(|e| WinError::from_win("recycle: SetOperationFlags", &e))?;
        op.DeleteItem(&item, &sink)
            .map_err(|e| WinError::from_win("recycle: DeleteItem", &e))?;
        let performed = op.PerformOperations();
        // A delete the sink stopped (it would have been for good) fails the operation: said
        // as what it is, so the caller can ask before deleting the file for good.
        if outcome.refused.load(Ordering::SeqCst) {
            tracing::info!(
                flags = format_args!("{:#x}", outcome.flags.load(Ordering::SeqCst)),
                "recycle: the shell would not recycle the file"
            );
            return Err(RecycleError::NoRecycleBin);
        }
        performed.map_err(|e| WinError::from_win("recycle: PerformOperations", &e))?;
        if op
            .GetAnyOperationsAborted()
            .map_err(|e| WinError::from_win("recycle: GetAnyOperationsAborted", &e))?
            .as_bool()
        {
            return Err(WinError::failed("recycle: aborted").into());
        }
    }
    let hr = outcome.result.load(Ordering::SeqCst);
    if hr < 0 {
        return Err(WinError::new("recycle: delete", hr).into());
    }
    if path.exists() {
        return Err(WinError::failed("recycle: the file is still there").into());
    }
    Ok(())
}

/// What the shell told the sink about the file.
#[derive(Default)]
struct Outcome {
    /// The shell was about to delete it for good: stopped.
    refused: AtomicBool,
    /// The delete's own result (an `HRESULT`).
    result: AtomicI32,
    /// The flags the shell gave the delete (`TSF_*`), for the log.
    flags: AtomicU32,
}

/// The file operation's sink for the one file: it stops the operation before a delete that
/// would not go to the Recycle Bin, and keeps the delete's result.
#[implement(IFileOperationProgressSink)]
struct RecycleOnly {
    outcome: Arc<Outcome>,
}

impl IFileOperationProgressSink_Impl for RecycleOnly_Impl {
    fn PreDeleteItem(&self, flags: u32, _item: Ref<IShellItem>) -> windows::core::Result<()> {
        self.outcome.flags.store(flags, Ordering::SeqCst);
        // The shell leaves this flag out when the item cannot be recycled (no Recycle Bin on
        // its drive, too big for it) and would be deleted for good. A failure here cancels
        // the delete and the rest of the operation.
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.outcome.refused.store(true, Ordering::SeqCst);
            return Err(E_ABORT.into());
        }
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        result: HRESULT,
        _recycled: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        self.outcome.result.store(result.0, Ordering::SeqCst);
        Ok(())
    }

    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn FinishOperations(&self, _result: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        _new_name: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostRenameItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        _new_name: &PCWSTR,
        _result: HRESULT,
        _created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PreMoveItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        _folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        _folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
        _result: HRESULT,
        _created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PreCopyItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        _folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        _folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
        _result: HRESULT,
        _created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PreNewItem(
        &self,
        _flags: u32,
        _folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostNewItem(
        &self,
        _flags: u32,
        _folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
        _template: &PCWSTR,
        _attributes: u32,
        _result: HRESULT,
        _created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, _total: u32, _done: u32) -> windows::core::Result<()> {
        Ok(())
    }

    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}
