//! Dynamic Refresh Rate (a laptop display switching between 60 and 120 Hz, say): the
//! compositor runs at the low rate until a program asks for a boost, and a swap chain sees
//! the low rate unless its process turns that off (learn.microsoft.com, "Compositor clock",
//! `DCompositionBoostCompositorClock`, `DXGIDisableVBlankVirtualization`). Without such a
//! display both calls change nothing ("the boost multiplier would be 1x").
//!
//! Both functions are looked up in their DLL when first needed, so a Windows without them
//! (older than build 22000 and 22502) only goes without.

use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{BOOL, HRESULT, PCSTR, PCWSTR, s, w};

type BoostFn = unsafe extern "system" fn(BOOL) -> HRESULT;
type DisableFn = unsafe extern "system" fn() -> HRESULT;

/// `name` from the system library `dll`, which stays loaded for the process's life.
fn export(dll: PCWSTR, name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    // SAFETY: loading a system library by name; its handle is never freed, so the function
    // pointer stays valid.
    let module = unsafe { LoadLibraryW(dll) }.ok()?;
    // SAFETY: a live module handle and a NUL-terminated name.
    unsafe { GetProcAddress(module, name) }
}

fn boost_fn() -> Option<BoostFn> {
    static F: OnceLock<Option<BoostFn>> = OnceLock::new();
    *F.get_or_init(|| {
        let f = export(w!("dcomp.dll"), s!("DCompositionBoostCompositorClock"))?;
        // SAFETY: dcomp.h: `HRESULT DCompositionBoostCompositorClock(BOOL enable)`, stdcall.
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, BoostFn>(f) })
    })
}

/// The compositor's clock boosted to the display's high rate while this lives: for an
/// overlay session, an editor drag, a pin drag. Windows counts the boosts per process, so
/// each one is undone once, when it is dropped; all of them end with the process.
#[derive(Debug)]
pub struct ClockBoost(BoostFn);

impl ClockBoost {
    /// Asks for the boost; `None` when Windows has no such call or refused it.
    pub fn start() -> Option<ClockBoost> {
        Self::start_with(boost_fn()?)
    }

    fn start_with(f: BoostFn) -> Option<ClockBoost> {
        // SAFETY: the compositor export and its test double take a plain BOOL.
        if unsafe { f(true.into()) }.is_err() {
            return None;
        }
        Some(ClockBoost(f))
    }
}

impl Drop for ClockBoost {
    fn drop(&mut self) {
        // SAFETY: the same function that took the request, still loaded.
        let _ = unsafe { (self.0)(false.into()) };
    }
}

/// Lets this process's swap chains see the display's real refreshes as the boost changes
/// them, rather than a steady fraction (60 Hz of a 60/120 Hz display): a drag's frames,
/// paced by their swap chain, then follow a boosted clock. Call once, before any swap chain
/// is made; it cannot be undone. Whether Windows took it (false without the call).
pub fn disable_vblank_virtualization() -> bool {
    let Some(f) = export(w!("dxgi.dll"), s!("DXGIDisableVBlankVirtualization")) else {
        return false;
    };
    // SAFETY: dxgi1_6.h: `HRESULT DXGIDisableVBlankVirtualization()`, stdcall.
    let f = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, DisableFn>(f) };
    // SAFETY: a plain call.
    unsafe { f() }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_boost_sends_no_disable() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static DISABLES: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn refuse(enable: BOOL) -> HRESULT {
            if !enable.as_bool() {
                DISABLES.fetch_add(1, Ordering::Relaxed);
            }
            HRESULT(-1)
        }

        assert!(ClockBoost::start_with(refuse).is_none());
        assert_eq!(DISABLES.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_boost_starts_and_ends() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static STARTS: AtomicUsize = AtomicUsize::new(0);
        static ENDS: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn accept(enable: BOOL) -> HRESULT {
            if enable.as_bool() {
                STARTS.fetch_add(1, Ordering::Relaxed);
            } else {
                ENDS.fetch_add(1, Ordering::Relaxed);
            }
            HRESULT(0)
        }
        let boost = ClockBoost::start_with(accept);
        assert!(boost.is_some());
        assert_eq!(STARTS.load(Ordering::Relaxed), 1);
        assert_eq!(ENDS.load(Ordering::Relaxed), 0);
        drop(boost);
        assert_eq!(STARTS.load(Ordering::Relaxed), 1);
        assert_eq!(ENDS.load(Ordering::Relaxed), 1);
    }
}
