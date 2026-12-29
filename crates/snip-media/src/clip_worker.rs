//! Workers whose failure must go back to the caller before it places a clip or GIF.

use std::thread::{Builder, Scope, ScopedJoinHandle};

use crate::MediaError;

/// `Scope::spawn` panics when Windows cannot start the thread. Keep that
/// failure on the same path as an encoder error so the temporary goes.
pub(crate) fn spawn<'s, T: Send + 's>(
    scope: &'s Scope<'s, '_>,
    role: &str,
    run: impl FnOnce() -> T + Send + 's,
) -> Result<ScopedJoinHandle<'s, T>, MediaError> {
    let start = || Builder::new().spawn_scoped(scope, run);
    #[cfg(test)]
    let start = || match REFUSE_AFTER.take() {
        Some(0) => Err(std::io::ErrorKind::WouldBlock.into()),
        more => {
            REFUSE_AFTER.set(more.map(|n| n - 1));
            start()
        }
    };
    start().map_err(|e| MediaError::Encoder(format!("cannot start {role}: {e}")))
}

#[cfg(test)]
thread_local! {
    /// Let this many workers start, then refuse just the next one.
    pub(crate) static REFUSE_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}
