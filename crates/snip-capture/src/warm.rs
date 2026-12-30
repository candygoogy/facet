//! Desktop Duplication sessions made ahead of a capture ([`WarmDuplication`]).
//!
//! Making a session (`IDXGIOutput5::DuplicateOutput1`) is part of what a freeze waits for. Made
//! while the screenshot key's modifiers are held, before its last key, the freeze only
//! acquires a frame. No frame is acquired ahead: while the session holds none, Windows keeps
//! the session's desktop image up to date ("the number of frames that the operating system
//! accumulated in the desktop image surface since the calling application processed the last
//! desktop image", `DXGI_OUTDUPL_FRAME_INFO::AccumulatedFrames`), so the first
//! `AcquireNextFrame` returns the desktop as it is then.
//!
//! While a session exists, Windows keeps that desktop image for it, a picture the size of the
//! monitor in graphics memory, and copies each change of the screen into it. It also counts
//! against Windows' limit of four duplicating processes per session
//! (`DXGI_ERROR_NOT_CURRENTLY_AVAILABLE`), and a process may have only one session per
//! monitor (`E_INVALIDARG`, "already duplicating this desktop output"): a session made ahead
//! must be dropped before a new one is made for its monitor. So they live briefly; the
//! caller drops them when the keys are let go, on display and session changes, and after a
//! short time.

use std::fmt;
use std::time::{Duration, Instant};

use snip_geometry::{Layout, Monitor, Rect};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIOutput5, IDXGIOutputDuplication};
use windows::core::Interface;

use crate::freeze::{
    DUPLICATION_FORMATS, Gpu, Use, adapter_outputs, outputs_by_monitor, screen_of,
};

/// Values kept per monitor, each found once by the monitor's handle and bounds.
#[derive(Debug)]
pub(crate) struct WarmSet<S> {
    entries: Vec<(isize, Rect, S)>,
}

impl<S> Default for WarmSet<S> {
    fn default() -> Self {
        WarmSet {
            entries: Vec::new(),
        }
    }
}

impl<S> WarmSet<S> {
    pub(crate) fn push(&mut self, monitor: isize, bounds: Rect, value: S) {
        self.entries.push((monitor, bounds, value));
    }

    /// Takes the value for the monitor with handle `monitor` and exactly these `bounds`: a
    /// monitor whose place or size changed since is not the same picture. Drop a stale
    /// session before the caller tries DuplicateOutput1 again on this output.
    pub(crate) fn take(&mut self, monitor: isize, bounds: Rect) -> Option<S> {
        let i = self.entries.iter().position(|(m, _, _)| *m == monitor)?;
        let (_, previous, value) = self.entries.swap_remove(i);
        (previous == bounds).then_some(value)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The monitors that have a value: handle and bounds.
    pub(crate) fn keys(&self) -> impl Iterator<Item = (isize, Rect)> + '_ {
        self.entries.iter().map(|(m, b, _)| (*m, *b))
    }
}

/// Destinations from one finished capture or unused prefix. No duplication
/// sessions are kept. Their next use overwrites every pixel on the same device.
pub struct SparePictures {
    device: ID3D11Device,
    pictures: Vec<(Monitor, ID3D11Texture2D)>,
}

impl SparePictures {
    pub(crate) fn new(
        device: ID3D11Device,
        pictures: Vec<(Monitor, ID3D11Texture2D)>,
    ) -> Option<Self> {
        (!pictures.is_empty()).then_some(Self { device, pictures })
    }

    /// Hand these destinations to sessions made ahead, or to a freeze
    /// without sessions. Nothing is written until an actual frame arrives.
    pub fn attach(self, sessions: Option<WarmDuplication>) -> WarmDuplication {
        match sessions {
            Some(mut warm) => {
                if warm.device == self.device && warm.pictures.is_empty() {
                    warm.pictures = self.pictures;
                }
                warm
            }
            None => WarmDuplication {
                device: self.device,
                sessions: WarmSet::default(),
                pictures: self.pictures,
                took: Duration::ZERO,
            },
        }
    }
}

pub(crate) fn take_picture(
    pictures: &mut Vec<(Monitor, ID3D11Texture2D)>,
    monitor: &Monitor,
) -> Option<ID3D11Texture2D> {
    let i = pictures.iter().position(|(m, _)| m == monitor)?;
    Some(pictures.swap_remove(i).1)
}

/// Desktop Duplication sessions made ahead for the monitors of a layout, for the next
/// [`crate::freeze_quick_with_defer`]. Dropping it ends them.
pub struct WarmDuplication {
    pub(crate) device: ID3D11Device,
    pub(crate) sessions: WarmSet<IDXGIOutputDuplication>,
    /// The textures the frames of those sessions are copied into, made ahead
    /// ([`WarmDuplication::make_pictures`]).
    pub(crate) pictures: Vec<(Monitor, ID3D11Texture2D)>,
    took: Duration,
}

impl WarmDuplication {
    /// Makes a session for each upright monitor on this adapter, acquiring no frame.
    /// The freeze still tries every monitor, including those rotated or unavailable now.
    /// Call it on the thread that freezes with `device`.
    pub fn make(device: &ID3D11Device, layout: &Layout) -> WarmDuplication {
        let started = Instant::now();
        let mut outputs = adapter_outputs(device, true).peekable();
        let mut sessions = WarmSet::default();
        // An adapter with no usable output cannot match any monitor.
        let monitors = if outputs.peek().is_none() {
            &[]
        } else {
            layout.monitors()
        };
        let mut find_output = outputs_by_monitor(outputs);
        for m in monitors {
            let Ok(screen) = screen_of(m.bounds) else {
                continue;
            };
            let Some(output) =
                find_output(screen.handle).and_then(|o| o.cast::<IDXGIOutput5>().ok())
            else {
                continue;
            };
            // SAFETY: the device is valid and on the output's adapter; the format list
            // outlives the call. The session ends when it is dropped.
            if let Ok(session) = unsafe { output.DuplicateOutput1(device, 0, &DUPLICATION_FORMATS) }
            {
                sessions.push(screen.handle.0 as isize, m.bounds, session);
            }
        }
        WarmDuplication {
            device: device.clone(),
            sessions,
            pictures: Vec::new(),
            took: started.elapsed(),
        }
    }

    /// Makes, for each monitor of `layout` with a session, the texture the freeze copies or
    /// tone-maps its frame into (`Use::Shown` for normal colour, `Use::Target` for HDR), and
    /// has the graphics card write one pixel of it: a new texture's first use costs the card
    /// about 1.4 ms at 4K (2026-12-11, provisional), which the overlay's first frame would
    /// otherwise wait for. They go with the sessions. Call it on the thread that freezes with
    /// the device. How many it made.
    pub fn make_pictures(&mut self, layout: &Layout) -> usize {
        if self.is_empty() {
            return 0;
        }
        let started = Instant::now();
        // SAFETY: a plain getter on a live device.
        let Ok(context) = (unsafe { self.device.GetImmediateContext() }) else {
            return 0;
        };
        let gpu = Gpu {
            device: &self.device,
            context: &context,
            owns_context: true,
        };
        let pixel = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: 1,
            bottom: 1,
            back: 1,
        };
        let black = [0u8; 4];
        let mut previous = std::mem::take(&mut self.pictures);
        for (_, bounds) in self.sessions.keys() {
            let Some(m) = layout.monitors().iter().find(|m| m.bounds == bounds) else {
                continue;
            };
            // Not written: the last overlay can still be fading with it.
            if let Some(texture) = take_picture(&mut previous, m) {
                self.pictures.push((m.clone(), texture));
                continue;
            }
            let usage = if m.hdr { Use::Target } else { Use::Shown };
            let Ok(texture) = gpu.texture(
                bounds.width(),
                bounds.height(),
                DXGI_FORMAT_B8G8R8A8_UNORM,
                usage,
                None,
            ) else {
                continue;
            };
            // SAFETY: one pixel of a live default-usage texture on this device; `black` holds
            // its 4 bytes.
            unsafe {
                context.UpdateSubresource(&texture, 0, Some(&pixel), black.as_ptr().cast(), 4, 4);
            }
            self.pictures.push((m.clone(), texture));
        }
        if !self.pictures.is_empty() {
            // Also with reused pictures only: what the last capture left on the context would
            // else go to the card in the freeze's first `AcquireNextFrame` (0.2 ms, 2026-12-28).
            // SAFETY: a plain call on the immediate context, on its own thread.
            unsafe { context.Flush() };
        }
        self.took += started.elapsed();
        self.pictures.len()
    }

    /// A prefix ended unused. Give up the sessions now, keeping only
    /// prepared SDR destinations for the next shortcut. Leave HDR conversion
    /// targets to their original capture, as for finished pictures.
    pub fn into_pictures(mut self) -> Option<SparePictures> {
        self.pictures.retain(|(m, _)| !m.hdr);
        SparePictures::new(self.device, self.pictures)
    }

    /// How many monitors have a session.
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// True when no monitor has a session.
    pub fn is_empty(&self) -> bool {
        self.sessions.len() == 0
    }

    /// How long making the sessions (and their pictures) took.
    pub fn took(&self) -> Duration {
        self.took
    }
}

impl fmt::Debug for WarmDuplication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WarmDuplication")
            .field("sessions", &self.sessions.len())
            .field("took", &self.took)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, right: i32) -> Rect {
        Rect {
            left,
            top: 0,
            right,
            bottom: 1080,
        }
    }

    #[test]
    fn a_session_is_used_once_for_its_own_monitor() {
        let mut set = WarmSet::default();
        set.push(1, rect(0, 1920), "left");
        set.push(2, rect(1920, 3840), "right");
        assert_eq!(set.take(2, rect(1920, 3840)), Some("right"));
        assert_eq!(set.take(2, rect(1920, 3840)), None);
        assert_eq!(set.len(), 1);
        assert_eq!(set.take(1, rect(0, 1920)), Some("left"));
        assert_eq!(set.len(), 0);
    }

    #[test]
    fn a_stale_session_is_released_before_duplicating_the_same_output_again() {
        use std::rc::Rc;
        let mut set = WarmSet::default();
        let session = Rc::new(());
        let live = Rc::downgrade(&session);
        set.push(1, rect(0, 1920), session);
        set.push(2, rect(1920, 3840), Rc::new(()));
        assert!(set.take(1, rect(-1920, 0)).is_none());
        // DuplicateOutput1 would reject a second session for output 1.
        assert!(
            live.upgrade().is_none(),
            "old session still owns the output"
        );
        assert!(set.take(2, rect(1920, 3840)).is_some());
    }

    #[test]
    fn a_monitor_that_moved_or_changed_size_gets_no_session() {
        let mut set = WarmSet::default();
        set.push(1, rect(0, 1920), ());
        assert_eq!(set.take(7, rect(0, 1920)), None);
        assert_eq!(
            set.len(),
            1,
            "an unrelated monitor leaves the session alone"
        );
        // Same handle, other bounds: the layout changed after the session was made.
        assert_eq!(set.take(1, rect(0, 2560)), None);
        assert_eq!(set.len(), 0);
    }
}
