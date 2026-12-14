//! The desktop compositor's and the display's running counts, for a drag's log: taken when
//! the drag starts and when it ends, their differences tell a display that refreshed
//! slower (fewer vblanks: it ran at a variable rate) from a compositor that only composed
//! fewer frames on a display that kept its rate.
//!
//! From DirectComposition's frame statistics (Windows 11): `DCompositionGetFrameId`
//! numbers the compositor's frames, `DCompositionGetTargetStatistics` gives the first
//! display's counts of the frames presented to it and of its vblanks. Two calls a sample,
//! twice a drag, never on a frame's way.
//!
//! On a 240 Hz display (2026-11-28) a drag of a focused overlay sometimes ran
//! with 75 vblanks a second or fewer where 240 were expected, for as long as the overlay
//! stayed open: the display ran at a variable rate the compositor did not drive.

use windows::Win32::Graphics::DirectComposition::{
    COMPOSITION_FRAME_ID_COMPLETED, COMPOSITION_FRAME_STATS, COMPOSITION_TARGET_ID,
    DCompositionGetFrameId, DCompositionGetStatistics, DCompositionGetTargetStatistics,
};
use windows::Win32::System::Performance::QueryPerformanceCounter;

/// The counts at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CompositorSample {
    /// When it was taken, in `QueryPerformanceCounter` ticks.
    pub qpc: i64,
    /// `None` when Windows could not say.
    pub counts: Option<TargetCounts>,
}

/// The last completed compositor frame's number, and the first display's counts by then.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TargetCounts {
    /// The compositor frame's number (`DCompositionGetFrameId`): one more each frame.
    pub frame: u64,
    /// `presentedStats.presentCount`: the frames the compositor presented to the display.
    pub presents: u32,
    /// `presentedStats.refreshCount`: the display's vblanks.
    pub refreshes: u32,
}

/// What happened between two samples ([`CompositorSample::since`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct CompositorDelta {
    pub ms: f64,
    /// The compositor's frames, its presents to the display, the display's vblanks; `None`
    /// when either sample lacks the counts.
    pub frames: Option<u64>,
    pub presents: Option<u32>,
    pub refreshes: Option<u32>,
}

impl CompositorSample {
    /// The counts now.
    pub(crate) fn now() -> CompositorSample {
        let mut qpc = 0i64;
        // SAFETY: `qpc` is a live local.
        let _ = unsafe { QueryPerformanceCounter(&mut qpc) };
        CompositorSample {
            qpc,
            counts: target_counts(),
        }
    }

    /// From `start` to this sample, with `freq` QPC ticks a second. The counts run on
    /// across their wrap.
    pub(crate) fn since(&self, start: &CompositorSample, freq: i64) -> CompositorDelta {
        let ticks = self.qpc.saturating_sub(start.qpc) as f64;
        let both = self.counts.zip(start.counts);
        CompositorDelta {
            ms: if freq > 0 {
                ticks * 1000.0 / freq as f64
            } else {
                0.0
            },
            frames: both.map(|(e, s)| e.frame.wrapping_sub(s.frame)),
            presents: both.map(|(e, s)| e.presents.wrapping_sub(s.presents)),
            refreshes: both.map(|(e, s)| e.refreshes.wrapping_sub(s.refreshes)),
        }
    }
}

/// Detailed snapshot of the last completed compositor frame and primary target statistics,
/// for opt-in per-window presentation traces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DetailedCounts {
    /// The completed compositor frame id (`DCompositionGetFrameId`).
    pub frame: u64,
    /// `presentedStats.presentCount`.
    pub presents: u32,
    /// `presentedStats.refreshCount`.
    pub refreshes: u32,
    /// `vblankDuration` in QPC ticks.
    pub vblank_duration: u64,
    /// `presentedStats.time` in QPC ticks.
    pub presented_time: u64,
}

/// Samples detailed compositor target statistics; `None` when Windows cannot say.
pub(crate) fn detailed_counts() -> Option<DetailedCounts> {
    // SAFETY: plain calls; every pointer is a live local, `ids` holds `ids.len()` entries.
    unsafe {
        let frame = DCompositionGetFrameId(COMPOSITION_FRAME_ID_COMPLETED).ok()?;
        let mut stats = COMPOSITION_FRAME_STATS::default();
        let mut ids = [COMPOSITION_TARGET_ID::default(); 8];
        let mut count = 0u32;
        DCompositionGetStatistics(
            frame,
            &mut stats,
            ids.len() as u32,
            Some(ids.as_mut_ptr()),
            Some(&mut count),
        )
        .ok()?;
        let first = ids.first().filter(|_| count > 0)?;
        let t = DCompositionGetTargetStatistics(frame, first).ok()?;
        Some(DetailedCounts {
            frame,
            presents: t.presentedStats.presentCount,
            refreshes: t.presentedStats.refreshCount,
            vblank_duration: t.vblankDuration,
            presented_time: t.presentedStats.time,
        })
    }
}

fn target_counts() -> Option<TargetCounts> {
    let d = detailed_counts()?;
    Some(TargetCounts {
        frame: d.frame,
        presents: d.presents,
        refreshes: d.refreshes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(qpc: i64, frame: u64, presents: u32, refreshes: u32) -> CompositorSample {
        CompositorSample {
            qpc,
            counts: Some(TargetCounts {
                frame,
                presents,
                refreshes,
            }),
        }
    }

    #[test]
    fn a_delta_counts_across_the_wrap_and_needs_both_samples() {
        // Two seconds at 10 MHz: 480 compositor frames, 250 presents, 480 vblanks, the
        // presents' count wrapping past u32::MAX.
        let start = sample(1_000, 7_000, u32::MAX - 99, 100);
        let end = sample(20_001_000, 7_480, 150, 580);
        let d = end.since(&start, 10_000_000);
        assert!((d.ms - 2000.0).abs() < 1e-9, "{d:?}");
        assert_eq!(
            (d.frames, d.presents, d.refreshes),
            (Some(480), Some(250), Some(480))
        );
        // A sample without the counts gives none, but still the time.
        let blind = CompositorSample {
            qpc: 20_001_000,
            counts: None,
        };
        let d = blind.since(&start, 10_000_000);
        assert_eq!((d.frames, d.presents, d.refreshes), (None, None, None));
        assert!((d.ms - 2000.0).abs() < 1e-9);
        // No frequency: no time.
        assert_eq!(end.since(&start, 0).ms, 0.0);
    }
}
