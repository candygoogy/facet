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

use snip_win::DisplayTargetKey;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectComposition::{
    COMPOSITION_FRAME_ID_COMPLETED, COMPOSITION_FRAME_STATS, COMPOSITION_TARGET_ID,
    COMPOSITION_TARGET_STATS, DCompositionGetFrameId, DCompositionGetStatistics,
    DCompositionGetTargetStatistics,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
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

/// Selects the [`COMPOSITION_TARGET_ID`] matching `key` from `ids`. Returns `None` when no
/// target matches — never silently falls back to `ids[0]`, which may belong to another monitor
/// running at a different refresh rate.
pub(crate) fn select_target(
    ids: &[COMPOSITION_TARGET_ID],
    key: DisplayTargetKey,
) -> Option<&COMPOSITION_TARGET_ID> {
    ids.iter()
        .find(|t| {
            t.displayAdapterLuid.LowPart == key.adapter_low
                && t.displayAdapterLuid.HighPart == key.adapter_high
                && t.vidPnSourceId == key.vid_pn_source_id
                && t.vidPnTargetId == key.vid_pn_target_id
        })
        .or_else(|| {
            ids.iter().find(|t| {
                t.renderAdapterLuid.LowPart == key.adapter_low
                    && t.renderAdapterLuid.HighPart == key.adapter_high
                    && t.vidPnSourceId == key.vid_pn_source_id
                    && t.vidPnTargetId == key.vid_pn_target_id
            })
        })
}

/// Extracts [`DetailedCounts`] for `key` from `ids`, calling `read_target` only for the
/// matched target.
pub(crate) fn detailed_counts_from_targets(
    frame: u64,
    ids: &[COMPOSITION_TARGET_ID],
    key: DisplayTargetKey,
    read_target: impl FnOnce(&COMPOSITION_TARGET_ID) -> Option<COMPOSITION_TARGET_STATS>,
) -> Option<DetailedCounts> {
    let target = select_target(ids, key)?;
    let t = read_target(target)?;
    Some(DetailedCounts {
        frame,
        presents: t.presentedStats.presentCount,
        refreshes: t.presentedStats.refreshCount,
        vblank_duration: t.vblankDuration,
        presented_time: t.presentedStats.time,
    })
}

/// Samples detailed compositor target statistics for the specific monitor identified by `key`;
/// returns `None` when `key` is `None` or Windows reports no matching target in the completed
/// frame.
pub(crate) fn detailed_counts_for_target(key: Option<DisplayTargetKey>) -> Option<DetailedCounts> {
    let key = key?;
    // SAFETY: plain calls; every pointer is a live local and `ids` holds its stated capacity.
    unsafe {
        let frame = DCompositionGetFrameId(COMPOSITION_FRAME_ID_COMPLETED).ok()?;
        let mut stats = COMPOSITION_FRAME_STATS::default();
        let mut stack = [COMPOSITION_TARGET_ID::default(); 16];
        let mut count = 0u32;
        DCompositionGetStatistics(
            frame,
            &mut stats,
            stack.len() as u32,
            Some(stack.as_mut_ptr()),
            Some(&mut count),
        )
        .ok()?;
        if count == 0 {
            return None;
        }
        let read = |id: &COMPOSITION_TARGET_ID| DCompositionGetTargetStatistics(frame, id).ok();
        if (count as usize) <= stack.len() {
            detailed_counts_from_targets(frame, &stack[..count as usize], key, read)
        } else {
            let mut heap = vec![COMPOSITION_TARGET_ID::default(); count as usize];
            let mut actual = 0u32;
            DCompositionGetStatistics(
                frame,
                &mut stats,
                heap.len() as u32,
                Some(heap.as_mut_ptr()),
                Some(&mut actual),
            )
            .ok()?;
            let len = (actual as usize).min(heap.len());
            detailed_counts_from_targets(frame, &heap[..len], key, read)
        }
    }
}

/// Convenience helper for opt-in trace rows when a window has not yet cached a
/// [`DisplayTargetKey`]: resolves the window's monitor and samples its matched target.
pub(crate) fn detailed_counts_for_window(hwnd: HWND) -> Option<DetailedCounts> {
    // SAFETY: plain handle query on our window.
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize;
    detailed_counts_for_target(snip_win::display_target_for_monitor(mon))
}

/// Samples detailed compositor target statistics for the first reported target; `None` when
/// Windows cannot say. Used by [`CompositorSample::now`].
fn detailed_counts_first() -> Option<DetailedCounts> {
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
    let d = detailed_counts_first()?;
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

    fn target_id(
        adapter_low: u32,
        adapter_high: i32,
        src: u32,
        tgt: u32,
        uid: u32,
    ) -> COMPOSITION_TARGET_ID {
        use windows::Win32::Foundation::LUID;
        COMPOSITION_TARGET_ID {
            displayAdapterLuid: LUID {
                LowPart: adapter_low,
                HighPart: adapter_high,
            },
            renderAdapterLuid: LUID {
                LowPart: adapter_low,
                HighPart: adapter_high,
            },
            vidPnSourceId: src,
            vidPnTargetId: tgt,
            uniqueId: uid,
        }
    }

    #[test]
    fn select_target_matches_display_in_forward_and_reversed_order_and_never_falls_back_to_first() {
        use windows::Win32::Graphics::DirectComposition::COMPOSITION_STATS;

        let key_fixed = DisplayTargetKey {
            adapter_low: 0x1001,
            adapter_high: 0,
            vid_pn_source_id: 0,
            vid_pn_target_id: 10,
        };
        let key_vrr = DisplayTargetKey {
            adapter_low: 0x1001,
            adapter_high: 0,
            vid_pn_source_id: 1,
            vid_pn_target_id: 20,
        };
        let t_fixed = target_id(0x1001, 0, 0, 10, 1);
        let t_vrr = target_id(0x1001, 0, 1, 20, 2);

        let reader = |id: &COMPOSITION_TARGET_ID| {
            let (refreshes, vblank, time) = if id.vidPnTargetId == 10 {
                (240, 41_667, 10_000_000)
            } else {
                (88, 113_636, 10_000_000)
            };
            Some(COMPOSITION_TARGET_STATS {
                vblankDuration: vblank,
                presentedStats: COMPOSITION_STATS {
                    presentCount: refreshes,
                    refreshCount: refreshes,
                    virtualRefreshCount: refreshes,
                    time,
                },
                ..Default::default()
            })
        };

        // Forward order [fixed, vrr]: key_vrr must select vrr, key_fixed must select fixed.
        let forward = [t_fixed, t_vrr];
        let vrr_fwd = detailed_counts_from_targets(500, &forward, key_vrr, reader).unwrap();
        let fix_fwd = detailed_counts_from_targets(500, &forward, key_fixed, reader).unwrap();
        assert_eq!(vrr_fwd.refreshes, 88);
        assert_eq!(vrr_fwd.vblank_duration, 113_636);
        assert_eq!(fix_fwd.refreshes, 240);
        assert_eq!(fix_fwd.vblank_duration, 41_667);

        // Reversed order [vrr, fixed]: both keys must still return their own target's stats.
        let reversed = [t_vrr, t_fixed];
        let vrr_rev = detailed_counts_from_targets(500, &reversed, key_vrr, reader).unwrap();
        let fix_rev = detailed_counts_from_targets(500, &reversed, key_fixed, reader).unwrap();
        assert_eq!(vrr_rev, vrr_fwd);
        assert_eq!(fix_rev, fix_fwd);

        // Target missing from the frame: must return None, never silently sample ids[0].
        let only_fixed = [t_fixed];
        assert_eq!(
            detailed_counts_from_targets(500, &only_fixed, key_vrr, reader),
            None
        );
    }

    #[test]
    fn live_primary_monitor_key_matches_compositor_target_when_available() {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};

        // SAFETY: plain read-only monitor query.
        let mon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        let key = snip_win::display_target_for_monitor(mon.0 as isize);
        if detailed_counts_first().is_some() {
            assert!(
                key.is_some(),
                "active desktop monitor must resolve to a DisplayTargetKey"
            );
            assert!(
                detailed_counts_for_target(key).is_some(),
                "resolved DisplayTargetKey ({key:?}) must match a live DComposition target"
            );
        }
    }
}
