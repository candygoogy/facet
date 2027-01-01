//! COM set-up for the calling thread.

use std::marker::PhantomData;

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{COINIT, CoInitializeEx, CoUninitialize};

/// COM is initialised on this thread while the guard lives.
pub struct Com {
    /// This guard initialised COM, so it must undo that.
    owned: bool,
    /// COM is set up per thread, so the guard must stay on its thread.
    _thread: PhantomData<*const ()>,
}

impl Com {
    /// Initialises COM on this thread with `mode`. A thread that already uses COM in the
    /// other mode is accepted as it is: COM is usable there, and it is not ours to undo.
    ///
    /// # Errors
    /// Returns any other COM initialization error.
    pub fn init(mode: COINIT) -> windows::core::Result<Com> {
        // SAFETY: no reserved pointer; balanced by `CoUninitialize` in `drop` when it succeeds.
        let hr = unsafe { CoInitializeEx(None, mode) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Com {
                owned: false,
                _thread: PhantomData,
            });
        }
        hr.ok()?;
        Ok(Com {
            owned: true,
            _thread: PhantomData,
        })
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: matches the successful `CoInitializeEx` of `init` on this same thread
            // (the guard is not `Send`, so it is dropped where it was made).
            unsafe { CoUninitialize() };
        }
    }
}
