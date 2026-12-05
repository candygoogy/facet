//! The error type of every fallible call in this crate.

use windows::Win32::Foundation::{E_FAIL, WIN32_ERROR};
use windows::core::HRESULT;

/// A Windows call that failed: what was being done, and the code Windows gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{context} failed (code {code:#010x})")]
pub struct WinError {
    /// What was being done, such as `"SetWindowsHookExW"` or `"journal: write"`.
    pub context: &'static str,
    /// The `HRESULT`. Win32 error codes are converted the way `HRESULT_FROM_WIN32` does.
    pub code: i32,
}

impl WinError {
    /// An error with a known code.
    pub fn new(context: &'static str, code: i32) -> Self {
        WinError { context, code }
    }

    /// The calling thread's last Windows error.
    pub(crate) fn last(context: &'static str) -> Self {
        Self::from_win(context, &windows::core::Error::from_thread())
    }

    /// From an error of the `windows` crate.
    pub(crate) fn from_win(context: &'static str, e: &windows::core::Error) -> Self {
        WinError {
            context,
            code: e.code().0,
        }
    }

    /// From a Win32 status code.
    pub(crate) fn from_win32(context: &'static str, e: WIN32_ERROR) -> Self {
        WinError {
            context,
            code: e.to_hresult().0,
        }
    }

    /// From a file system error; `E_FAIL` when it carries no Windows code.
    pub(crate) fn from_io(context: &'static str, e: &std::io::Error) -> Self {
        let code = e
            .raw_os_error()
            .and_then(|c| u32::try_from(c).ok())
            .map_or(E_FAIL, HRESULT::from_win32);
        WinError {
            context,
            code: code.0,
        }
    }

    /// A failure with no Windows code of its own.
    pub(crate) fn failed(context: &'static str) -> Self {
        WinError {
            context,
            code: E_FAIL.0,
        }
    }
}
